use super::*;

impl GitGraph {
    pub(super) fn reveal_if_selected(&self, sha: &str, cx: &mut Context<Self>) {
        // select_entry skips scrolling when the user has already selected this commit.
        if let Some(index) = self.selected_entry_idx
            && self
                .selected_commit_sha
                .is_some_and(|selected| selected.to_string() == sha)
        {
            self.table_interaction_state.update(cx, |state, cx| {
                state
                    .scroll_handle
                    .scroll_to_item(index, ScrollStrategy::Center);
                cx.notify();
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn scroll_handle_for_test(&self, cx: &App) -> UniformListScrollHandle {
        self.table_interaction_state.read(cx).scroll_handle.clone()
    }
}
