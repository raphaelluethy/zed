use super::ProjectSymbolsDelegate;

impl ProjectSymbolsDelegate {
    pub fn skip_empty_queries(mut self) -> Self {
        self.skip_empty_queries = true;
        self
    }

    pub(super) fn clear_matches(&mut self) {
        // A later query must not re-filter an earlier server response while it waits.
        self.visible_match_candidates = Default::default();
        self.external_match_candidates = Default::default();
        self.symbols.clear();
        self.matches.clear();
        self.selected_match_index = 0;
    }
}
