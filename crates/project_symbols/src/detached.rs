#[cfg(test)]
mod tests;

use super::ProjectSymbolsDelegate;
use gpui::Task;
use project::Symbol;
use std::rc::Rc;
use util::ResultExt;

impl ProjectSymbolsDelegate {
    /// An empty query cancels the request but leaves the last rows available
    /// for display and confirmation while the host debounces the next query.
    pub fn skip_empty_queries(mut self) -> Self {
        self.detached_query = Some(Default::default());
        self
    }

    /// Only tracks requests for hosts that opted into `skip_empty_queries`.
    pub fn is_updating_matches(&self) -> bool {
        self.detached_query
            .as_ref()
            .is_some_and(|query| query.strong_count() > 0)
    }

    pub(super) fn track_query(
        &mut self,
        request: Task<anyhow::Result<Vec<Symbol>>>,
    ) -> impl Future<Output = anyhow::Result<Vec<Symbol>>> + use<> {
        // Only the latest task owns its token. Dropping an older task cannot
        // clear a newer query's loading state, even if cancellation is delayed.
        let pending = self.detached_query.as_mut().map(|query| {
            let token = Rc::new(());
            *query = Rc::downgrade(&token);
            token
        });
        async move {
            // Detached pickers still display the previous query's results, so
            // a failed replacement must clear them. Standalone already filtered.
            let result = request.await;
            if pending.is_some() {
                Ok(result.log_err().unwrap_or_default())
            } else {
                result
            }
        }
    }
}
