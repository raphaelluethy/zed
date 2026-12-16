use super::ProjectSymbolsDelegate;
use std::rc::Rc;

impl ProjectSymbolsDelegate {
    pub fn skip_empty_queries(mut self) -> Self {
        self.skip_empty_queries = true;
        self
    }

    /// Only tracks requests for hosts that opted into `skip_empty_queries`.
    pub fn is_updating_matches(&self) -> bool {
        self.pending_query.strong_count() > 0
    }

    pub(super) fn track_query(&mut self) -> Option<Rc<()>> {
        // Only the latest task owns its token. Dropping an older task cannot
        // clear a newer query's loading state, even if cancellation is delayed.
        self.skip_empty_queries.then(|| {
            let token = Rc::new(());
            self.pending_query = Rc::downgrade(&token);
            token
        })
    }

    pub(super) fn clear_matches(&mut self) {
        self.pending_query = Default::default();
        // A later query must not re-filter an earlier server response while it waits.
        self.visible_match_candidates = Default::default();
        self.external_match_candidates = Default::default();
        self.symbols.clear();
        self.matches.clear();
        self.selected_match_index = 0;
    }
}
