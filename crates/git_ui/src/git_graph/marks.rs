use super::*;
use collections::HashSet;

impl GitGraph {
    pub fn selected_commits(&self) -> &HashSet<Oid> {
        &self.marked_commits
    }

    pub(super) fn handle_mark_click(
        &mut self,
        index: usize,
        event: &ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.modifiers().secondary(cx) {
            if !self.marked_commits.is_empty() {
                self.marked_commits.clear();
                cx.notify();
            }
            return false;
        }
        if let Some(commit) = self.graph_data.commits.get(index) {
            let sha = commit.data.sha;
            if !self.marked_commits.remove(&sha) {
                self.marked_commits.insert(sha);
            }
            cx.notify();
        }
        true
    }

    pub(super) fn retain_visible_marks(&mut self, repository: &Repository) {
        if !self.marked_commits.is_empty()
            && let Some(data) = repository.get_graph_data(self.log_source.clone(), self.log_order)
        {
            self.marked_commits
                .retain(|sha| data.commit_oid_to_index.contains_key(sha));
        }
    }

    pub(super) fn comparison_pair(&self, cx: &App) -> Option<[Oid; 2]> {
        if self.selected_commits().len() != 2 {
            return None;
        }
        let mut selected = self.selected_commits().iter().copied();
        let (first, second) = (selected.next()?, selected.next()?);
        let repository = self.get_repository(cx)?;
        let graph = repository
            .read(cx)
            .get_graph_data(self.log_source.clone(), self.log_order)?;
        let indices = &graph.commit_oid_to_index;
        let first_is_lower = indices.get(&first)? > indices.get(&second)?;
        let oldest_first = self.log_order == LogOrder::ReverseChronological;
        Some(if first_is_lower != oldest_first {
            [first, second]
        } else {
            [second, first]
        })
    }

    pub(super) fn rows_with_marks(&self, range: Range<usize>) -> Vec<(Rc<CommitEntry>, bool)> {
        self.graph_data.commits[range]
            .iter()
            .map(|row| (row.clone(), self.marked_commits.contains(&row.data.sha)))
            .collect()
    }

    pub(super) fn is_marked(&self, index: usize) -> bool {
        !self.marked_commits.is_empty()
            && self
                .graph_data
                .commits
                .get(index)
                .is_some_and(|row| self.marked_commits.contains(&row.data.sha))
    }

    pub(super) fn marked_graph(&self, cx: &Context<Self>) -> Option<Entity<Self>> {
        (!self.marked_commits.is_empty()).then(|| cx.entity())
    }
}
