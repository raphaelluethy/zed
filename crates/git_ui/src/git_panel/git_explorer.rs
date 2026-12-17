mod menus;

use super::*;
use crate::commit_view::CommitViewOptions;
use fuzzy::StringMatchCandidate;
use git::{repository::Worktree, stash::StashEntry};
use std::path::PathBuf;
use ui::ListItem;

actions!(
    git_panel,
    [
        /// Activates the Explorer tab.
        ActivateExplorerTab,
    ]
);

#[derive(Clone, PartialEq)]
enum Target {
    Folder(SharedString),
    Branch { name: SharedString, remote: bool },
    Worktree(PathBuf),
    Stash(Oid),
}

struct Row {
    target: Target,
    depth: usize,
    label: SharedString,
    sha: Option<SharedString>,
    stash_index: Option<usize>,
    current: bool,
    on_remote: bool,
}

impl Row {
    fn new(target: Target, depth: usize, label: impl Into<SharedString>) -> Self {
        Self {
            target,
            depth,
            label: label.into(),
            sha: None,
            stash_index: None,
            current: false,
            on_remote: false,
        }
    }

    fn build(branches: &[Branch], worktrees: &[Worktree], stashes: &[StashEntry]) -> Vec<Self> {
        let remote_names = branches
            .iter()
            .filter(|branch| branch.is_remote())
            .filter_map(|branch| branch.name().split_once('/').map(|(_, name)| name))
            .collect::<HashSet<_>>();
        let mut rows = Vec::with_capacity(branches.len() + worktrees.len() + stashes.len() + 4);
        for (remote, section, prefix) in [
            (false, "Local", "refs/heads/"),
            (true, "Remote", "refs/remotes/"),
        ] {
            rows.push(Self::new(Target::Folder(prefix.into()), 0, section));
            let mut sorted = branches
                .iter()
                .filter(|branch| branch.is_remote() == remote)
                .collect::<Vec<_>>();
            sorted.sort_unstable_by(|left, right| left.ref_name.cmp(&right.ref_name));
            // Sorted refs with the same folder prefix (including its slash) are contiguous.
            let mut previous = "";
            for branch in sorted {
                let name = branch.name();
                let mut depth = 1;
                let mut start = 0;
                for (end, _) in name.match_indices('/') {
                    let folder = &name[..=end];
                    if !previous.starts_with(folder) {
                        rows.push(Self::new(
                            Target::Folder(format!("{prefix}{folder}").into()),
                            depth,
                            &name[start..end],
                        ));
                    }
                    depth += 1;
                    start = end + 1;
                }
                let on_remote = !remote
                    && (remote_names.contains(name)
                        || branch.upstream.as_ref().is_some_and(|upstream| {
                            upstream.is_remote() && upstream.tracking.status().is_some()
                        }));
                rows.push(Self {
                    target: Target::Branch {
                        name: name.into(),
                        remote,
                    },
                    sha: branch
                        .most_recent_commit
                        .as_ref()
                        .map(|commit| commit.sha.clone()),
                    stash_index: None,
                    depth,
                    label: name[start..].into(),
                    current: branch.is_head,
                    on_remote,
                });
                previous = name;
            }
        }
        rows.push(Self::new(
            Target::Folder("worktrees".into()),
            0,
            "Worktrees",
        ));
        for worktree in worktrees.iter().filter(|worktree| !worktree.is_bare) {
            rows.push(Self::new(
                Target::Worktree(worktree.path.clone()),
                1,
                format!("{} · {}", worktree.display_name(), worktree.path.display()),
            ));
        }
        rows.push(Self::new(Target::Folder("stashes".into()), 0, "Stashes"));
        for stash in stashes {
            rows.push(Self {
                stash_index: Some(stash.index),
                ..Self::new(
                    Target::Stash(stash.oid),
                    1,
                    format!("stash@{{{}}} · {}", stash.index, stash.message),
                )
            });
        }
        rows
    }

    fn candidate(&self, index: usize) -> Option<StringMatchCandidate> {
        let text = match &self.target {
            Target::Folder(_) => return None,
            Target::Branch { name, .. } => name,
            _ => &self.label,
        };
        Some(StringMatchCandidate::new(index, text))
    }
}

pub(super) struct GitExplorer {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    repository: Option<RepositoryId>,
    branches: Arc<[Branch]>,
    worktrees: Arc<[Worktree]>,
    stashes: Arc<[StashEntry]>,
    focus: FocusHandle,
    filter: Entity<Editor>,
    scroll: UniformListScrollHandle,
    visible: bool,
    dirty: bool,
    filter_dirty: bool,
    pending: Option<(Arc<AtomicBool>, Task<()>)>,
    rows: Vec<Row>,
    candidates: Arc<Vec<StringMatchCandidate>>,
    collapsed: HashSet<SharedString>,
    indices: Vec<usize>,
    selected: usize,
    filtered: bool,
}

impl GitExplorer {
    fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter branches, worktrees, stashes…", window, cx);
            editor
        });
        cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                this.cancel_refresh();
                this.filter_dirty = true;
                if this.visible {
                    cx.notify();
                }
            }
        })
        .detach();
        let store = project.read(cx).git_store().clone();
        cx.subscribe(&store, |this, _, event, cx| {
            if matches!(
                event,
                GitStoreEvent::ActiveRepositoryChanged(_)
                    | GitStoreEvent::RepositoryUpdated(
                        _,
                        RepositoryEvent::BranchListChanged
                            | RepositoryEvent::StashEntriesChanged
                            | RepositoryEvent::GitWorktreeListChanged,
                        true
                    )
            ) {
                this.cancel_refresh();
                this.dirty = true;
                if this.visible {
                    cx.notify();
                }
            }
        })
        .detach();
        Self {
            project,
            workspace,
            repository: None,
            branches: Arc::default(),
            worktrees: Arc::default(),
            stashes: Arc::default(),
            focus: cx.focus_handle(),
            filter,
            scroll: UniformListScrollHandle::new(),
            visible: false,
            dirty: true,
            filter_dirty: false,
            pending: None,
            rows: Vec::new(),
            candidates: Arc::default(),
            collapsed: HashSet::default(),
            indices: Vec::new(),
            selected: 0,
            filtered: false,
        }
    }

    fn hide(&mut self) {
        self.visible = false;
        self.cancel_refresh();
    }

    fn cancel_refresh(&mut self) {
        // Leave the inputs dirty until their results have been published.
        if let Some((cancel, _task)) = self.pending.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let repository = self.project.read(cx).active_repository(cx);
        let repository = repository.as_ref().map(|repository| repository.read(cx));
        let id = repository.map(|repository| repository.id);
        if self.repository != id {
            self.repository = id;
            self.rows = Vec::new();
            self.candidates = Arc::default();
            self.indices = Vec::new();
            self.collapsed = HashSet::default();
            self.selected = 0;
            self.scroll = UniformListScrollHandle::new();
        }
        let Some(repository) = repository else {
            self.branches = Arc::default();
            self.worktrees = Arc::default();
            self.stashes = Arc::default();
            self.dirty = false;
            self.filter_dirty = false;
            self.filtered = false;
            return;
        };
        self.dirty = self.rows.is_empty()
            || !Arc::ptr_eq(&self.branches, &repository.branch_list)
            || !Arc::ptr_eq(&self.worktrees, &repository.linked_worktrees)
            || !Arc::ptr_eq(&self.stashes, &repository.stash_entries.entries);
        if !self.dirty && !self.filter_dirty {
            return;
        }
        let query = self.filter.read(cx).text(cx);
        if !self.dirty && query.trim().is_empty() {
            self.filter_dirty = false;
            self.filtered = false;
            self.show_expanded();
            self.select(0, cx);
            return;
        }
        let branches = repository.branch_list.clone();
        let worktrees = repository.linked_worktrees.clone();
        let stashes = repository.stash_entries.entries.clone();
        let previous = (self.dirty && !self.rows.is_empty()).then(|| {
            (
                self.branches.clone(),
                self.worktrees.clone(),
                self.stashes.clone(),
            )
        });
        let mut rebuild = self.dirty;
        let filter_dirty = self.filter_dirty;
        let mut candidates = self.candidates.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_match = cancel.clone();
        let executor = cx.background_executor().clone();
        let build = cx.background_spawn(async move {
            // Replication can replace the slices without changing their contents.
            if let Some((old_branches, old_worktrees, old_stashes)) = previous
                && stashes == old_stashes
                && worktrees == old_worktrees
                && branches == old_branches
            {
                rebuild = false;
            }
            let rows = rebuild.then(|| {
                let rows = Row::build(&branches, &worktrees, &stashes);
                candidates = Arc::new(
                    rows.iter()
                        .enumerate()
                        .filter_map(|(index, row)| row.candidate(index))
                        .collect(),
                );
                rows
            });
            let indices = if (rebuild || filter_dirty) && !query.trim().is_empty() {
                let matches = fuzzy::match_strings(
                    candidates.clone(),
                    query.trim(),
                    false,
                    true,
                    candidates.len(),
                    cancel_match,
                    executor,
                )
                .await;
                Some(matches.into_iter().map(|item| item.candidate_id).collect())
            } else {
                None
            };
            (branches, worktrees, stashes, rows, candidates, indices)
        });
        let task = cx.spawn(async move |this, cx| {
            let (branches, worktrees, stashes, rows, candidates, indices) = build.await;
            this.update(cx, |this, cx| {
                this.pending = None;
                this.dirty = false;
                this.filter_dirty = false;
                this.branches = branches;
                this.worktrees = worktrees;
                this.stashes = stashes;
                if rows.is_none() && !filter_dirty {
                    cx.notify();
                    return;
                }
                let keep = if filter_dirty {
                    None
                } else {
                    this.row(this.selected).map(|row| row.target.clone())
                };
                if let Some(rows) = rows {
                    this.rows = rows;
                    this.candidates = candidates;
                    if !this.collapsed.is_empty() {
                        this.collapsed = this
                            .rows
                            .iter()
                            .filter_map(|row| match &row.target {
                                Target::Folder(path) if this.collapsed.contains(path) => {
                                    Some(path.clone())
                                }
                                _ => None,
                            })
                            .collect();
                    }
                }
                this.filtered = indices.is_some();
                if let Some(indices) = indices {
                    this.indices = indices;
                } else {
                    this.show_expanded();
                }
                this.restore_selection(keep, cx);
            })
            .ok();
        });
        self.pending = Some((cancel, task));
    }

    fn show_expanded(&mut self) {
        self.indices.clear();
        let mut hidden_below = usize::MAX;
        for (index, row) in self.rows.iter().enumerate() {
            if row.depth > hidden_below {
                continue;
            }
            self.indices.push(index);
            hidden_below = match &row.target {
                Target::Folder(path) if self.collapsed.contains(path) => row.depth,
                _ => usize::MAX,
            };
        }
    }

    fn row(&self, index: usize) -> Option<&Row> {
        self.rows.get(*self.indices.get(index)?)
    }

    #[cfg(test)]
    pub(super) fn rows_for_test(&self) -> Vec<(usize, String, bool, bool)> {
        self.indices
            .iter()
            .filter_map(|index| self.rows.get(*index))
            .map(|row| (row.depth, row.label.to_string(), row.current, row.on_remote))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn candidates_for_test(&self) -> Arc<Vec<StringMatchCandidate>> {
        self.candidates.clone()
    }

    #[cfg(test)]
    pub(super) fn selection_for_test(&self) -> Option<(usize, SharedString)> {
        self.row(self.selected)
            .map(|row| (self.selected, row.label.clone()))
    }

    #[cfg(test)]
    pub(super) fn filter_for_test(&self) -> Entity<Editor> {
        self.filter.clone()
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index.min(self.indices.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn restore_selection(&mut self, keep: Option<Target>, cx: &mut Context<Self>) {
        let index = keep.map_or(0, |target| {
            self.indices
                .iter()
                .position(|index| {
                    self.rows
                        .get(*index)
                        .is_some_and(|row| row.target == target)
                })
                .unwrap_or(self.selected)
        });
        self.select(index, cx);
    }

    fn toggle(&mut self, path: SharedString, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.show_expanded();
        cx.notify();
    }

    fn navigate_tree(&mut self, expand: bool, cx: &mut Context<Self>) {
        if self.filtered {
            return;
        }
        let Some(row) = self.row(self.selected) else {
            return;
        };
        let depth = row.depth;
        if let Target::Folder(path) = &row.target
            && self.collapsed.contains(path) == expand
        {
            self.toggle(path.clone(), cx);
        } else if expand {
            let next = self.selected + 1;
            if self.row(next).is_some_and(|child| child.depth > depth) {
                self.select(next, cx);
            }
        } else if let Some(parent) = (0..self.selected)
            .rev()
            .find(|index| self.row(*index).is_some_and(|parent| parent.depth < depth))
        {
            self.select(parent, cx);
        }
    }

    fn worktree_is_open(&self, path: &Path, cx: &App) -> bool {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .any(|worktree| worktree.read(cx).abs_path().as_ref() == path)
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty || self.filter_dirty {
            return;
        }
        let project = self.project.read(cx);
        let Some(repository) = project.active_repository(cx) else {
            return;
        };
        let Some(row) = self.row(index) else { return };
        let target = row.target.clone();
        let sha = row.sha.clone();
        let stash_index = row.stash_index;
        let store = project.git_store().clone();
        let id = repository.read(cx).id;
        if Some(id) != self.repository {
            return;
        }
        self.select(index, cx);
        self.focus.focus(window, cx);
        match target {
            Target::Folder(path) => self.toggle(path, cx),
            Target::Branch { .. } => {
                let Some(sha) = sha else { return };
                self.workspace
                    .update(cx, |workspace, cx| {
                        crate::git_graph::open_or_reuse_graph_with_focus(
                            workspace,
                            id,
                            store,
                            LogSource::All,
                            Some(sha.to_string()),
                            false,
                            window,
                            cx,
                        );
                    })
                    .log_err();
            }
            Target::Worktree(path) => {
                let project = self.project.read(cx);
                let repository = repository.read(cx);
                if !project.is_via_collab()
                    && !self.worktree_is_open(&path, cx)
                    && let Some(worktree) = repository
                        .linked_worktrees
                        .iter()
                        .find(|worktree| worktree.path == path)
                {
                    let display_name = worktree.directory_name(
                        Some(&repository.work_directory_abs_path),
                        repository.path_style,
                    );
                    window.dispatch_action(
                        Box::new(zed_actions::SwitchWorktree { path, display_name }),
                        cx,
                    );
                }
            }
            Target::Stash(oid) => CommitView::open(
                oid.to_string(),
                repository.downgrade(),
                self.workspace.clone(),
                CommitViewOptions {
                    stash: stash_index,
                    ..Default::default()
                },
                window,
                cx,
            ),
        }
    }

    fn render_row(&self, index: usize, cx: &Context<Self>) -> Option<ListItem> {
        let row = self.row(index)?;
        let label = match &row.target {
            Target::Branch { name, .. } if self.filtered => name,
            _ => &row.label,
        };
        let open = matches!(&row.target, Target::Worktree(path) if self.worktree_is_open(path, cx));
        let icon = match &row.target {
            Target::Folder(path) if self.collapsed.contains(path) => IconName::ChevronRight,
            Target::Folder(_) => IconName::ChevronDown,
            _ if row.current || open => IconName::Check,
            Target::Branch { remote: true, .. } if self.filtered => IconName::Server,
            Target::Branch { .. } => IconName::GitBranch,
            Target::Worktree(_) => IconName::GitWorktree,
            Target::Stash(_) => IconName::Archive,
        };
        let disabled_reason = match row.target {
            Target::Worktree(_) if open => Some("Already open in this project"),
            Target::Worktree(_) if self.project.read(cx).is_via_collab() => {
                Some("Guests can't switch worktrees")
            }
            Target::Branch { .. } if row.sha.is_none() => Some("No commits on this branch yet"),
            _ => None,
        };
        let color = if disabled_reason.is_some() {
            Color::Disabled
        } else if row.current {
            Color::Accent
        } else {
            Color::Default
        };
        let depth = if self.filtered { 0 } else { row.depth };
        Some(
            ListItem::new(("explorer-row", index))
                .aria_role(gpui::Role::TreeItem)
                .aria_label(label.clone())
                .indent_level(depth)
                .indent_step_size(px(TREE_INDENT))
                .toggle_state(self.selected == index)
                .when_some(disabled_reason, |item, reason| {
                    item.tooltip(Tooltip::text(reason))
                })
                .start_slot(
                    Icon::new(icon)
                        .size(IconSize::Small)
                        .color(if row.current || open {
                            Color::Accent
                        } else {
                            Color::Muted
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .debug_selector(|| format!("git-explorer-row-{index}"))
                        .child(
                            Label::new(label.clone())
                                .color(color)
                                .truncate()
                                .when(row.depth == 0, |label| {
                                    label.weight(gpui::FontWeight::MEDIUM)
                                }),
                        ),
                )
                .when(row.on_remote, |item| {
                    item.end_slot(
                        div()
                            .id("on-remote")
                            .tooltip(Tooltip::text("On remote"))
                            .child(
                                Icon::new(IconName::Public)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
                .when(!matches!(row.target, Target::Folder(_)), |item| {
                    item.on_secondary_mouse_down(cx.listener(
                        move |this, event: &MouseDownEvent, window, cx| {
                            this.open_menu(index, event.position, window, cx);
                        },
                    ))
                }),
        )
    }
}

impl Focusable for GitExplorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for GitExplorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A closed dock also calls set_active(true) when its selected panel changes.
        self.visible = true;
        if (self.dirty || self.filter_dirty) && self.pending.is_none() {
            self.refresh(cx);
        }
        let empty = if self.repository.is_none() {
            "No active repository"
        } else if self.rows.is_empty() || self.filter_dirty {
            "Loading…"
        } else {
            "No matches"
        };
        v_flex()
            .id("git-explorer")
            .track_focus(&self.focus)
            .key_context(GitPanel::list_key_context(GitPanelTab::Explorer, cx))
            .flex_1()
            .overflow_hidden()
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(this.selected + 1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.select(this.selected.saturating_sub(1), cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectLast, _, cx| {
                this.select(this.indices.len().saturating_sub(1), cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::SelectChild, _, cx| this.navigate_tree(true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectParent, _, cx| this.navigate_tree(false, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.activate(this.selected, window, cx)
            }))
            // GitPanel handles these against the Changes selection even when its list is hidden.
            .on_action(|_: &FocusChanges, _, _| {})
            .on_action(|_: &menu::SecondaryConfirm, _, _| {})
            .on_action(|_: &ViewFile, _, _| {})
            .on_action(|_: &git::FileHistory, _, _| {})
            .on_action(|_: &CopyPath, _, _| {})
            .on_action(|_: &CopyRelativePath, _, _| {})
            .on_action(|_: &ViewUnstagedChanges, _, _| {})
            .on_action(|_: &ViewStagedChanges, _, _| {})
            .on_action(|_: &git::ToggleStaged, _, _| {})
            .on_action(|_: &git::StageRange, _, _| {})
            .on_action(|_: &git::StageFile, _, _| {})
            .on_action(|_: &git::UnstageFile, _, _| {})
            .on_action(|_: &git::StageSection, _, _| {})
            .on_action(|_: &git::UnstageSection, _, _| {})
            .on_action(|_: &RestoreFile, _, _| {})
            .on_action(|_: &git::AddToGitignore, _, _| {})
            .on_action(|_: &git::AddToGitInfoExclude, _, _| {})
            .on_action(|_: &CollapseSelectedEntry, _, _| {})
            .on_action(|_: &ExpandSelectedEntry, _, _| {})
            .on_action(|_: &FirstEntry, _, _| {})
            .on_action(|_: &NextEntry, _, _| {})
            .on_action(|_: &PreviousEntry, _, _| {})
            .on_action(|_: &LastEntry, _, _| {})
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                if this.filtered || this.filter.read(cx).is_focused(window) {
                    this.filter
                        .update(cx, |editor, cx| editor.clear(window, cx));
                    this.focus.focus(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(
                cx.listener(|this, _: &zed_actions::buffer_search::Deploy, window, cx| {
                    this.filter.focus_handle(cx).focus(window, cx);
                }),
            )
            .child(
                h_flex()
                    .m_1p5()
                    .px_1p5()
                    .gap_1()
                    .h_8()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().colors().border_variant)
                    .bg(cx.theme().colors().editor_background)
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(self.filter.clone()),
            )
            .when(self.indices.is_empty(), |this| {
                this.child(GitPanel::render_history_placeholder(empty))
            })
            .when(!self.indices.is_empty(), |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .overflow_hidden()
                        .child(
                            uniform_list(
                                "git-explorer-list",
                                self.indices.len(),
                                cx.processor(|this, range: Range<usize>, _, cx| {
                                    range
                                        .filter_map(|index| this.render_row(index, cx))
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .size_full()
                            .track_scroll(&self.scroll),
                        )
                        .vertical_scrollbar_for(&self.scroll, window, cx),
                )
            })
    }
}

impl GitPanel {
    pub(super) fn explorer_tab(
        &self,
        tab: impl FnOnce(
            ElementId,
            bool,
            bool,
            SharedString,
            GitPanelTab,
            Box<dyn Action>,
        ) -> gpui::Stateful<gpui::Div>,
    ) -> [AnyElement; 2] {
        [
            Divider::vertical()
                .color(ui::DividerColor::BorderFaded)
                .h_full()
                .into_any_element(),
            tab(
                ElementId::Name("explorer-tab".into()),
                self.active_tab == GitPanelTab::Explorer,
                false,
                "Explorer".into(),
                GitPanelTab::Explorer,
                ActivateExplorerTab.boxed_clone(),
            )
            .debug_selector(|| "git-explorer-tab".into())
            .into_any_element(),
        ]
    }

    pub(super) fn explorer_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        self.explorer
            .as_ref()
            .filter(|_| self.active_tab == GitPanelTab::Explorer)
            .map(|explorer| explorer.focus_handle(cx))
    }

    pub(super) fn activate_explorer_tab(
        &mut self,
        _: &ActivateExplorerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_tab(GitPanelTab::Explorer, window, cx);
    }

    pub(super) fn open_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_branch_changes();
        self.set_commit_history(CommitHistory::Loading, cx);
        self._repo_subscriptions.clear();
        if self.explorer.is_none() {
            let explorer = cx.new(|cx| {
                GitExplorer::new(self.project.clone(), self.workspace.clone(), window, cx)
            });
            cx.on_focus(&self.focus_handle, window, |this, window, cx| {
                if let Some(focus) = this.explorer_focus_handle(cx) {
                    focus.focus(window, cx);
                }
            })
            .detach();
            explorer.focus_handle(cx).focus(window, cx);
            self.explorer = Some(explorer);
        }
    }

    pub(super) fn hide_explorer(&self, cx: &mut App) {
        if let Some(explorer) = &self.explorer
            && explorer.read(cx).visible
        {
            explorer.update(cx, |explorer, _| explorer.hide());
        }
    }
}
