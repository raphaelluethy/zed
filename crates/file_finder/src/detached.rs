#[cfg(test)]
mod tests;

use super::*;

impl FileFinderDelegate {
    /// The host owns dismissal and forwards project events to [`Self::handle_project_event`].
    pub fn new_detached(workspace: &Workspace, cx: &App) -> Self {
        let mut delegate = Self::new(
            WeakEntity::new_invalid(),
            workspace.weak_handle(),
            workspace.project().clone(),
            None,
            Vec::new(),
            false,
            None,
            cx,
        );
        delegate.pending_history_query = Some(String::new());
        delegate
    }

    pub fn is_updating_matches(&self) -> bool {
        self.pending_history_query.is_some()
            || self.search_in_flight.load(atomic::Ordering::Acquire)
    }

    pub fn path_for_match(&self, index: usize, cx: &App) -> Option<PathBuf> {
        self.matches.get(index)?.abs_path(&self.project, cx)
    }

    /// The file finder's create suggestion would take precedence over a real
    /// result from another source in a combined picker.
    pub fn existing_match_count(&self) -> usize {
        self.matches
            .matches
            .iter()
            .rposition(|item| !matches!(item, Match::CreateNew(_)))
            .map_or(0, |index| index + 1)
    }

    pub(super) fn load_detached_history(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        // The first query can run inside the workspace update that creates the host.
        let workspace = self.workspace.clone();
        self.history_refresh = cx.spawn_in(window, async move |picker, cx| {
            let Ok(history) = workspace.read_with(cx, FileFinder::load_history) else {
                picker
                    .update(cx, |picker, _| picker.delegate.pending_history_query = None)
                    .ok();
                return;
            };
            let (current_path, items) = history.await;
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.currently_opened_path = current_path;
                    picker.delegate.history_items = items;
                    if let Some(query) = picker.delegate.pending_history_query.take() {
                        picker.delegate.refresh_history(window, cx);
                        picker.update_matches(query, window, cx);
                    }
                })
                .ok();
        });
    }

    /// Drive a searchable picker with `set_query`: both refreshes and asynchronous
    /// history pruning read the current query from the picker's editor.
    pub fn handle_project_event(
        picker: &Entity<Picker<Self>>,
        event: &project::Event,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entries_updated = match event {
            project::Event::WorktreeUpdatedEntries(..) => true,
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => false,
            _ => return,
        };
        picker.update(cx, |picker, cx| {
            // The pending query will run against the latest worktree as soon as history loads.
            if picker.delegate.pending_history_query.is_some() {
                return;
            }
            if entries_updated {
                picker.delegate.refresh_history(window, cx);
                picker.delegate.debounce_next_refresh = true;
            }
            picker.refresh(window, cx);
        });
    }
}
