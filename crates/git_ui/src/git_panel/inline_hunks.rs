use super::*;
use buffer_diff::BufferDiffEvent;
use project::git_store::diff_buffer_list::LoadedDiffBuffer;

const MAX_EXPANSIONS: usize = 8;
const MAX_HUNKS: usize = 200;

actions!(
    git_panel,
    [
        /// Shows or hides the hunks of the selected file in Changes.
        ToggleHunks,
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Loading,
    Message(SharedString),
    Change {
        key: TreeKey,
        staged: bool,
        range: Range<language::Anchor>,
        label: SharedString,
    },
}

pub(super) struct Expansion {
    order: usize,
    rows: Vec<Rc<Row>>,
    buffers: Vec<(bool, LoadedDiffBuffer)>,
    depth: usize,
    _load: Task<()>,
    subscriptions: Vec<Subscription>,
}

impl GitPanel {
    pub(super) fn invalidate_hunks(&mut self, event: &GitStoreEvent) {
        if matches!(event, GitStoreEvent::RepositoryUpdated(..)) {
            self.inline_hunks
                .retain(|_, expansion| !expansion.buffers.is_empty());
        } else {
            self.inline_hunks.clear();
        }
    }

    pub(super) fn append_hunks(
        &mut self,
        expansions: &mut HashMap<TreeKey, Expansion>,
        section: Section,
        indices: Option<&mut Vec<usize>>,
    ) {
        if self.collapsed_sections.contains(&section) {
            return;
        }
        let Some(entry) = self.entries.last().and_then(GitListEntry::status_entry) else {
            return;
        };
        let key = TreeKey {
            section,
            path: entry.repo_path.clone(),
        };
        if let Some(mut expansion) = expansions.remove(&key) {
            expansion.depth = self.entries.last().map_or(0, GitListEntry::depth);
            let start = self.entries.len();
            self.entries
                .extend(expansion.rows.iter().cloned().map(GitListEntry::Hunk));
            if let Some(indices) = indices {
                indices.extend(start..self.entries.len());
            }
            self.inline_hunks.insert(key, expansion);
        }
    }

    pub(super) fn collapse_hunks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.inline_hunks.is_empty() {
            self.inline_hunks.clear();
            self.update_visible_entries(window, cx);
        }
    }

    pub(super) fn hovered_change(
        &self,
        window: &Window,
        flat_indices: Option<&[usize]>,
    ) -> Option<usize> {
        if self.context_menu.is_some() {
            return None;
        }
        let scroll = &self.scroll_handle.0.borrow().base_handle;
        let position = window.mouse_position();
        let bounds = scroll.bounds();
        if !bounds.contains(&position) {
            return None;
        }
        let height = self.list_item_height().to_pixels(window.rem_size());
        let offset = position.y - bounds.top() - scroll.offset().y;
        if height <= px(0.) || offset < px(0.) {
            return None;
        }
        let row = (offset / height).floor() as usize;
        match &self.view_mode {
            GitPanelViewMode::Tree(state) => state.logical_indices.get(row).copied(),
            GitPanelViewMode::Flat => {
                flat_indices.map_or(Some(row), |indices| indices.get(row).copied())
            }
        }
    }

    fn hunk_key(&self, index: usize) -> Option<TreeKey> {
        let key = self.file_row_key(index)?;
        if matches!(key.section, Section::Branch | Section::Conflict)
            || self
                .entries
                .get(index)?
                .status_entry()?
                .status
                .is_conflicted()
        {
            return None;
        }
        Some(key)
    }

    pub(super) fn toggle_selected_hunks(
        &mut self,
        _: &ToggleHunks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.selected_entry
            && let Some(key) = self.hunk_key(index)
        {
            self.toggle_hunks(index, key, window, cx);
        }
    }

    fn toggle_hunks(
        &mut self,
        index: usize,
        key: TreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_hunks.remove(&key).is_none()
            && let Some(repository) = &self.active_repository
            && let Some(entry) = self.entries.get(index).and_then(GitListEntry::status_entry)
        {
            self.load_hunks(
                key,
                Self::stage_status_for_entry(entry, repository.read(cx)),
                window,
                cx,
            );
        }
        self.update_visible_entries(window, cx);
    }

    pub(super) fn hunk_toggle(&self, index: usize, cx: &Context<Self>) -> Option<impl IntoElement> {
        if self.selected_entry != Some(index) && self.hovered_change != Some(index) {
            return None;
        }
        let key = self.hunk_key(index)?;
        let expanded = self.inline_hunks.contains_key(&key);
        let icon = if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let label = if expanded {
            "Collapse Hunks"
        } else {
            "Show Hunks"
        };
        Some(
            gpui::svg()
                .path(icon.path())
                .id(("hunks", index))
                .role(gpui::Role::Button)
                .aria_label(label)
                .occlude()
                .cursor_pointer()
                .flex_none()
                .size(IconSize::Small.rems())
                .text_color(cx.theme().colors().icon_muted)
                .rounded_sm()
                .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                .debug_selector(|| {
                    format!(
                        "git-hunks-{:?}-{}",
                        key.section,
                        key.path.as_std_path().display()
                    )
                })
                .tooltip(Tooltip::for_action_title(label, &ToggleHunks))
                .on_click(cx.listener(move |panel, _, window, cx| {
                    cx.stop_propagation();
                    if panel.hunk_key(index).as_ref() == Some(&key) {
                        panel.toggle_hunks(index, key.clone(), window, cx);
                    }
                })),
        )
    }

    fn load_hunks(
        &mut self,
        key: TreeKey,
        staging: StageStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self
            .active_repository
            .as_ref()
            .and_then(|repository| repository.read(cx).repo_path_to_project_path(&key.path, cx));
        let project = self.project.clone();
        let loading = Rc::new(Row::Loading);
        let rows = vec![loading.clone()];
        let task = cx.spawn_in(window, {
            let key = key.clone();
            async move |panel, cx| {
                let result = async {
                    let path = path.context("File outside the project")?;
                    let buffer = project
                        .update(cx, |project, cx| project.open_buffer(path, cx))
                        .await?;
                    let mut buffers = Vec::new();
                    for (base, include) in [
                        (
                            DiffBase::Staged,
                            key.section != Section::Unstaged && staging.has_staged(),
                        ),
                        (
                            DiffBase::Index,
                            key.section != Section::Staged && staging.has_unstaged(),
                        ),
                    ] {
                        if include {
                            let loaded = SoloDiffView::buffer_diff_for_diff_base(
                                &project,
                                buffer.clone(),
                                &base,
                                cx,
                            )
                            .await?;
                            buffers.push((base == DiffBase::Staged, loaded));
                        }
                    }
                    anyhow::Ok(buffers)
                }
                .await;
                panel
                    .update_in(cx, |panel, window, cx| {
                        let Some(expansion) = panel.inline_hunks.get_mut(&key) else {
                            return;
                        };
                        // A second click can reopen the same path before this load finishes.
                        if !expansion
                            .rows
                            .first()
                            .is_some_and(|row| Rc::ptr_eq(row, &loading))
                        {
                            return;
                        }
                        expansion.rows.clear();
                        match result {
                            Ok(buffers) => expansion.buffers = buffers,
                            Err(error) => expansion
                                .rows
                                .push(Rc::new(Row::Message(error.to_string().into()))),
                        }
                        let mut omitted = 0;
                        for (staged, loaded) in &expansion.buffers {
                            let text = loaded.display_buffer.read(cx).text_snapshot();
                            let diff = loaded.diff.read(cx).snapshot(cx);
                            let mut hunks = diff.hunks(&text);
                            for hunk in hunks.by_ref().take(MAX_HUNKS - expansion.rows.len()) {
                                let start = hunk.range.start.row + 1;
                                let end = hunk.range.end.row + u32::from(hunk.range.end.column > 0);
                                let label = if start >= end {
                                    format!("Line {start}")
                                } else {
                                    format!("Lines {start}–{end}")
                                };
                                expansion.rows.push(Rc::new(Row::Change {
                                    key: key.clone(),
                                    staged: *staged,
                                    range: hunk.buffer_range,
                                    label: label.into(),
                                }));
                            }
                            omitted += hunks.count();
                            let diff_key = key.clone();
                            expansion.subscriptions.push(cx.subscribe_in(
                                &loaded.diff,
                                window,
                                move |panel, _, event, window, cx| {
                                    if let BufferDiffEvent::DiffChanged(change) = event
                                        && (change.base_text_changed
                                            || change.changed_range.is_some())
                                        && panel.inline_hunks.remove(&diff_key).is_some()
                                    {
                                        panel.update_visible_entries(window, cx);
                                    }
                                },
                            ));
                            let key = key.clone();
                            expansion.subscriptions.push(cx.subscribe_in(
                                &loaded.display_buffer,
                                window,
                                move |panel, _, event, window, cx| {
                                    if matches!(event, BufferEvent::Edited { .. })
                                        && panel.inline_hunks.remove(&key).is_some()
                                    {
                                        panel.update_visible_entries(window, cx);
                                    }
                                },
                            ));
                        }
                        if omitted > 0 {
                            expansion.rows.push(Rc::new(Row::Message(
                                format!("{omitted} more hunks. Open the diff to see the rest.")
                                    .into(),
                            )));
                        } else if expansion.rows.is_empty() {
                            expansion
                                .rows
                                .push(Rc::new(Row::Message("No text hunks".into())));
                        }
                        panel.update_visible_entries(window, cx);
                    })
                    .log_err();
            }
        });
        let order = self
            .inline_hunks
            .values()
            .map(|entry| entry.order)
            .max()
            .unwrap_or(0)
            + 1;
        if self.inline_hunks.len() == MAX_EXPANSIONS
            && let Some((oldest, _)) = self
                .inline_hunks
                .iter()
                .min_by_key(|(_, entry)| entry.order)
        {
            let oldest = oldest.clone();
            self.inline_hunks.remove(&oldest);
        }
        self.inline_hunks.insert(
            key,
            Expansion {
                order,
                rows,
                depth: 0,
                _load: task,
                buffers: Vec::new(),
                subscriptions: Vec::new(),
            },
        );
    }

    pub(super) fn render_hunk(
        &self,
        index: usize,
        row: &Rc<Row>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut line = h_flex().min_w_0().h(self.list_item_height()).pl_8().gap_2();
        let label = match row.as_ref() {
            Row::Loading => "Loading hunks…".into(),
            Row::Message(message) => message.clone(),
            Row::Change {
                staged, label, key, ..
            } => {
                let action = if *staged { "Unstage" } else { "Stage" };
                let expansion = self.inline_hunks.get(key);
                if let Some(expansion) = expansion {
                    line = line.pl(px(32. + TREE_INDENT * expansion.depth as f32));
                }
                let row = row.clone();
                line = line.child(
                    div()
                        .debug_selector(|| format!("git-hunk-{action}-{label}"))
                        .child(
                            Button::new(("toggle-hunk", index), action)
                                .size(ButtonSize::Compact)
                                .disabled(!self.has_write_access(cx) || expansion.is_none())
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.apply_hunk(row.clone(), window, cx)
                                })),
                        ),
                );
                label.clone()
            }
        };
        line.child(
            Label::new(label)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .single_line()
                .truncate(),
        )
        .into_any_element()
    }

    fn can_apply_hunk(&self, key: &TreeKey, row: &Rc<Row>, cx: &App) -> bool {
        self.has_write_access(cx)
            && self.inline_hunks.get(key).is_some_and(|expansion| {
                expansion
                    .rows
                    .iter()
                    .any(|candidate| Rc::ptr_eq(candidate, row))
            })
    }

    fn apply_hunk(&mut self, row: Rc<Row>, window: &mut Window, cx: &mut Context<Self>) {
        let Row::Change {
            key, staged, range, ..
        } = row.as_ref()
        else {
            return;
        };
        let Some(expansion) = self.inline_hunks.get(key) else {
            return;
        };
        if !self.can_apply_hunk(key, &row, cx) {
            return;
        }
        let Some((_, loaded)) = expansion
            .buffers
            .iter()
            .find(|(is_staged, _)| is_staged == staged)
        else {
            return;
        };
        let buffer = loaded.main_buffer.clone();
        let diff = loaded.diff.clone();
        let project = self.project.clone();
        let staged = *staged;
        let range = range.clone();
        let key = key.clone();
        let prompt = (!staged && buffer.read(cx).is_dirty()).then(|| {
            window.prompt(
                PromptLevel::Info,
                "Save this file before staging the hunk?",
                None,
                &["Save and Stage", "Cancel"],
                cx,
            )
        });
        cx.spawn_in(window, async move |panel, cx| {
            if let Some(prompt) = prompt {
                if prompt.await? != 0
                    || !panel.read_with(cx, |panel, cx| panel.can_apply_hunk(&key, &row, cx))?
                {
                    return anyhow::Ok(());
                }
                let save = project.update(cx, |project, cx| {
                    anyhow::ensure!(
                        !buffer.read(cx).has_conflict(),
                        "Resolve the file conflict before staging"
                    );
                    anyhow::Ok(project.save_buffer(buffer.clone(), cx))
                })?;
                save.await?;
            }
            panel.update_in(cx, |panel, window, cx| {
                if !panel.can_apply_hunk(&key, &row, cx) {
                    return Ok(());
                }
                project.update(cx, |project, cx| {
                    if staged {
                        project.unstage_staged_hunks(diff, vec![range], cx)
                    } else {
                        project.stage_hunks(buffer, diff, vec![range], cx)
                    }
                })?;
                panel.inline_hunks.retain(|other, _| other.path != key.path);
                panel.update_visible_entries(window, cx);
                Ok(())
            })?
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }
}
