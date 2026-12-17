#[cfg(test)]
mod tests;

use super::*;
use futures::StreamExt;
use std::{
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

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

    pub(super) fn stream_matches(
        &mut self,
        query: &str,
        filter: String,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        if query.trim().is_empty() {
            self.detached_query = Some(Default::default());
            return Task::ready(());
        }
        let token = Rc::new(());
        self.detached_query = Some(Rc::downgrade(&token));
        let project = self.project.read(cx);
        self.show_worktree_root_name = project.visible_worktrees(cx).count() > 1;
        let trees = Arc::new(
            project
                .worktrees(cx)
                .map(|tree| {
                    let tree = tree.read(cx);
                    (tree.id(), tree.snapshot())
                })
                .collect::<std::collections::HashMap<_, _>>(),
        );
        let mut batches = project
            .lsp_store()
            .update(cx, |store, cx| store.symbols_stream(query, cx));
        cx.spawn(async move |picker, cx| {
            let _token = token;
            let cancelled = Arc::new(AtomicBool::new(false));
            let _cancel = util::defer({
                let cancelled = cancelled.clone();
                move || cancelled.store(true, Ordering::Release)
            });
            let mut winners = Vec::new();
            while let Some(batch) = batches.next().await {
                let Some(batch) = batch.log_err().filter(|batch| !batch.is_empty()) else {
                    continue;
                };
                let (best, symbols, matches) = cx
                    .background_spawn({
                        let trees = trees.clone();
                        let filter = filter.clone();
                        let cancelled = cancelled.clone();
                        async move {
                            // A result below the top 100 cannot move up as more servers reply.
                            winners.extend(batch);
                            let (visible, external): (Vec<_>, Vec<_>) = winners
                                .iter()
                                .enumerate()
                                .map(|(index, symbol)| {
                                    StringMatchCandidate::new(index, symbol.label.filter_text())
                                })
                                .partition(|candidate| match &winners[candidate.id].path {
                                    SymbolLocation::InProject(path) => trees
                                        .get(&path.worktree_id)
                                        .and_then(|tree| tree.entry_for_path(&path.path))
                                        .is_some_and(|entry| !entry.is_ignored),
                                    SymbolLocation::OutsideProject { .. } => false,
                                });
                            let (symbols, matches) =
                                rank(&winners, [visible, external], &filter, &cancelled);
                            (symbols.clone(), symbols, matches)
                        }
                    })
                    .await;
                winners = best;
                if !matches.is_empty()
                    && picker
                        .update(cx, |picker, cx| {
                            picker.delegate.symbols = symbols;
                            picker.delegate.matches = matches;
                            cx.notify();
                        })
                        .is_err()
                {
                    return;
                }
            }
            if winners.is_empty() {
                picker
                    .update(cx, |picker, _| {
                        picker.delegate.symbols.clear();
                        picker.delegate.matches.clear();
                    })
                    .ok();
            }
        })
    }
}

fn rank(
    symbols: &[Symbol],
    groups: [Vec<StringMatchCandidate>; 2],
    filter: &str,
    cancelled: &AtomicBool,
) -> (Vec<Symbol>, Vec<StringMatch>) {
    const LIMIT: usize = 100;
    let mut ranked = Vec::new();
    let mut matches = Vec::new();
    for candidates in groups {
        let mut group = fuzzy::match_strings_sync(
            &candidates,
            filter,
            false,
            true,
            LIMIT - matches.len(),
            cancelled,
        );
        group.sort_unstable_by_key(|item| {
            (
                Reverse(OrderedFloat(item.score)),
                symbols[item.candidate_id].label.filter_text(),
            )
        });
        for mut item in group.into_iter().take(LIMIT - matches.len()) {
            let symbol = &symbols[item.candidate_id];
            for position in &mut item.positions {
                *position += symbol.label.filter_range.start;
            }
            item.candidate_id = ranked.len();
            ranked.push(symbol.clone());
            matches.push(item);
        }
    }
    (ranked, matches)
}
