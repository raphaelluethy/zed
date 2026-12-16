#[cfg(test)]
mod tests;

use super::*;

impl FileFinderDelegate {
    /// The host owns dismissal and forwards project events to [`Self::handle_project_event`].
    pub fn new_detached(workspace: &Workspace, cx: &App) -> Self {
        let mut delegate = Self::new(
            None,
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

    pub(super) fn load_detached_history(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        // The first query can run inside the workspace update that creates the host.
        let workspace = self.workspace.clone();
        self.history_refresh = cx.spawn_in(window, async move |picker, cx| {
            let Ok(history) = workspace.read_with(cx, FileFinder::load_history) else {
                return;
            };
            let (current_path, items) = history.await;
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.currently_opened_path = current_path;
                    picker.delegate.history_items = items;
                    picker.delegate.refresh_history(window, cx);
                    if let Some(query) = picker.delegate.pending_history_query.take() {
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
        match event {
            project::Event::WorktreeUpdatedEntries(..) => picker.update(cx, |picker, cx| {
                if picker.delegate.pending_history_query.is_none() {
                    picker.delegate.refresh_history(window, cx);
                }
                picker.delegate.debounce_next_refresh = true;
                picker.refresh(window, cx);
            }),
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                picker.update(cx, |picker, cx| picker.refresh(window, cx));
            }
            _ => {}
        }
    }
}
