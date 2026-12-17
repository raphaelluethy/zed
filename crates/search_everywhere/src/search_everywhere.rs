mod preview;
#[cfg(test)]
mod tests;

use command_palette::CommandPaletteDelegate;
use file_finder::FileFinderDelegate;
use gpui::{
    AnyElement, App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable,
    Render, Subscription, Task, WeakEntity, Window, actions,
};
use language::SymbolKind;
use picker::{ErasedEditor, Picker, PickerDelegate, PreviewUpdate, ScrollBehavior};
use preview::PreviewTarget;
use project::{Project, Symbol};
use project_symbols::ProjectSymbolsDelegate;
use std::{cell::RefCell, sync::Arc, time::Duration};
use ui::{Divider, ListItem, ListSubHeader, ToggleButtonGroup, ToggleButtonSimple, prelude::*};
use workspace::{DismissDecision, ModalView, Workspace};

actions!(
    search_everywhere,
    [
        /// Searches files, project symbols and available actions together.
        Toggle,
        /// Switches to the next Search Everywhere tab.
        NextTab,
        /// Switches to the previous Search Everywhere tab.
        PreviousTab,
    ]
);

const SYMBOL_DELAY: Duration = Duration::from_millis(150);
const GROUP_LIMIT: usize = 5;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(SearchEverywhere::toggle);
    })
    .detach();
}

struct SearchEverywhere {
    picker: Entity<Picker<SearchDelegate>>,
}

impl SearchEverywhere {
    fn toggle(
        workspace: &mut Workspace,
        _: &Toggle,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if workspace.active_modal::<Self>(cx).is_some() {
            workspace.hide_modal(window, cx);
            return;
        }
        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }
        let Some(focus) = window.focused(cx) else {
            return;
        };
        let handle = cx.weak_entity();
        let project = workspace.project().clone();
        let actions = CommandPaletteDelegate::for_focused(handle.clone(), focus, window, cx);
        let files = FileFinderDelegate::new_detached(workspace, cx);
        workspace.toggle_modal(window, cx, |window, cx: &mut Context<Self>| {
            let modal = cx.weak_entity();
            let picker = cx.new(|cx: &mut Context<Picker<SearchDelegate>>| {
                let files =
                    cx.new(|cx| Picker::uniform_list(files, window, cx).reopenable(false, cx));
                let actions =
                    cx.new(|cx| Picker::uniform_list(actions, window, cx).reopenable(false, cx));
                let preview = Arc::new(preview::SearchPreview::new(project.clone(), cx));
                let delegate = SearchDelegate {
                    modal,
                    workspace: handle,
                    _subscriptions: [
                        cx.observe_in(&files, window, |picker, files, window, cx| {
                            let results = file_matches(&files.read(cx).delegate);
                            SearchDelegate::source_updated(picker, Tab::Files, results, window, cx);
                        }),
                        cx.observe_in(&actions, window, |picker, actions, window, cx| {
                            let results = action_matches(&actions.read(cx).delegate);
                            SearchDelegate::source_updated(
                                picker,
                                Tab::Actions,
                                results,
                                window,
                                cx,
                            );
                        }),
                        cx.subscribe_in(&project, window, |picker, _, event, window, cx| {
                            FileFinderDelegate::handle_project_event(
                                &picker.delegate.files,
                                event,
                                window,
                                cx,
                            );
                        }),
                    ],
                    project,
                    files,
                    actions,
                    symbols: None,
                    symbol_delay: None,
                    tab: Tab::All,
                    query: String::new(),
                    file_results: Results::default(),
                    action_results: Results::default(),
                    symbol_results: Results::default(),
                    rows: Vec::new(),
                    count: 0,
                    selected: 0,
                    selection_moved: false,
                    selected_symbol: None,
                    pending_confirm: None,
                    preview_target: RefCell::default(),
                };
                Picker::uniform_list_with_preview(delegate, preview, window, cx)
                    .reopenable(false, cx)
                    .initial_width(rems(42.))
                    .show_scrollbar(true)
            });
            Self { picker }
        });
    }

    fn cycle(&self, step: usize, window: &mut Window, cx: &mut App) {
        self.picker.update(cx, |picker, cx| {
            let index = (picker.delegate.tab as usize + step) % Tab::ORDER.len();
            picker.delegate.set_tab(Tab::ORDER[index], window, cx);
        });
    }
}

impl EventEmitter<DismissEvent> for SearchEverywhere {}

impl ModalView for SearchEverywhere {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        self.picker.update(cx, |picker, _| {
            picker.delegate.pending_confirm = None;
            picker.delegate.symbol_delay = None;
            picker.delegate.symbols = None;
        });
        DismissDecision::Dismiss(true)
    }
}

impl Focusable for SearchEverywhere {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for SearchEverywhere {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("SearchEverywhere")
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.cycle(Tab::ORDER.len() - 1, window, cx)
            }))
            .child(self.picker.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    All,
    Types,
    Files,
    Symbols,
    Actions,
}

impl Tab {
    const ORDER: [Self; 5] = [
        Self::All,
        Self::Types,
        Self::Files,
        Self::Symbols,
        Self::Actions,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Types => "Types",
            Self::Files => "Files",
            Self::Symbols => "Symbols",
            Self::Actions => "Actions",
        }
    }

    fn includes(self, source: Self) -> bool {
        self == Self::All || self == source || (self == Self::Types && source == Self::Symbols)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Heading(Tab),
    File(usize),
    Symbol(usize),
    Action(usize),
    More(Tab, SharedString),
}

#[derive(Default, PartialEq, Eq)]
struct Results {
    count: usize,
    pending: bool,
}

struct SearchDelegate {
    modal: WeakEntity<SearchEverywhere>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    files: Entity<Picker<FileFinderDelegate>>,
    actions: Entity<Picker<CommandPaletteDelegate>>,
    symbols: Option<(Entity<Picker<ProjectSymbolsDelegate>>, Subscription)>,
    symbol_delay: Option<Task<()>>,
    _subscriptions: [Subscription; 3],
    tab: Tab,
    query: String,
    file_results: Results,
    action_results: Results,
    symbol_results: Results,
    // Only All and Types need an index mapping. Single-source tabs can be arbitrarily long.
    rows: Vec<Row>,
    count: usize,
    selected: usize,
    selection_moved: bool,
    selected_symbol: Option<Symbol>,
    pending_confirm: Option<bool>,
    preview_target: RefCell<Option<PreviewTarget>>,
}

fn same_symbol(left: &Symbol, right: &Symbol) -> bool {
    left.path == right.path
        && left.name == right.name
        && left.range() == right.range()
        && left.container_name == right.container_name
        && left.kind == right.kind
        && left.source_language_server_id == right.source_language_server_id
}

impl SearchDelegate {
    fn is_searching(&self) -> bool {
        self.file_results.pending || self.action_results.pending || self.symbol_results.pending
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if self.tab != tab {
            self.tab = tab;
            self.pending_confirm = None;
            cx.defer_in(window, |picker, window, cx| picker.refresh(window, cx));
        }
    }

    fn update_symbols(
        &mut self,
        query_changed: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if !self.tab.includes(Tab::Symbols) || self.query.trim().is_empty() {
            self.symbol_delay = None;
            self.symbols = None;
            self.symbol_results = Results::default();
            return;
        }
        if !query_changed && (self.symbol_delay.is_some() || self.symbols.is_some()) {
            return;
        }
        self.symbol_delay = None;
        if let Some((symbols, _)) = &self.symbols {
            if symbols.read(cx).delegate.is_updating_matches() {
                // Cancel the old request before starting the next debounce interval.
                symbols.update(cx, |picker, cx| picker.set_query("", window, cx));
            } else if symbols.read(cx).query(cx) == self.query {
                // Backspacing during debounce can restore the last settled query.
                self.symbol_results.pending = false;
                return;
            }
        }
        self.symbol_results.pending = true;
        self.symbol_delay = Some(cx.spawn_in(window, async move |picker, cx| {
            cx.background_executor().timer(SYMBOL_DELAY).await;
            picker
                .update_in(cx, |picker, window, cx| {
                    let delegate = &mut picker.delegate;
                    delegate.symbol_delay = None;
                    let (symbols, _) = delegate.symbols.get_or_insert_with(|| {
                        let source = ProjectSymbolsDelegate::new(
                            delegate.workspace.clone(),
                            delegate.project.clone(),
                        )
                        .skip_empty_queries();
                        let symbols = cx.new(|cx| {
                            Picker::uniform_list(source, window, cx).reopenable(false, cx)
                        });
                        let subscription =
                            cx.observe_in(&symbols, window, |picker, symbols, window, cx| {
                                let symbols = &symbols.read(cx).delegate;
                                if picker.delegate.symbol_delay.is_none() {
                                    let results = Results {
                                        count: symbols.match_count(),
                                        pending: symbols.is_updating_matches(),
                                    };
                                    SearchDelegate::source_updated(
                                        picker,
                                        Tab::Symbols,
                                        results,
                                        window,
                                        cx,
                                    );
                                }
                            });
                        (symbols, subscription)
                    });
                    symbols.update(cx, |picker, cx| {
                        picker.set_query(&delegate.query, window, cx)
                    });
                })
                .ok();
        }));
    }

    fn row(&self, index: usize) -> Option<Row> {
        if index >= self.count {
            return None;
        }
        match self.tab {
            Tab::All | Tab::Types => self.rows.get(index).cloned(),
            Tab::Files => Some(Row::File(index)),
            Tab::Symbols => Some(Row::Symbol(index)),
            Tab::Actions => Some(Row::Action(index)),
        }
    }

    fn add_group(&mut self, tab: Tab, count: usize, row: fn(usize) -> Row) {
        if count == 0 {
            return;
        }
        self.rows.push(Row::Heading(tab));
        self.rows.extend((0..count.min(GROUP_LIMIT)).map(row));
        if count > GROUP_LIMIT {
            let label = format!("Show all {count} {}", tab.label().to_lowercase());
            self.rows.push(Row::More(tab, label.into()));
        }
    }

    fn counts(&self) -> [usize; 3] {
        [
            self.file_results.count,
            self.symbol_results.count,
            self.action_results.count,
        ]
    }

    fn has_pinned_symbol(&self) -> bool {
        self.tab == Tab::All
            && self
                .rows
                .iter()
                .any(|row| matches!(row, Row::Symbol(index) if *index >= GROUP_LIMIT))
    }

    fn rebuild(&mut self, cx: &App) -> usize {
        let previous = if let Some(selected) = &self.selected_symbol {
            self.symbols.as_ref().and_then(|(symbols, _)| {
                let symbols = &symbols.read(cx).delegate;
                (0..symbols.match_count())
                    .find(|&index| {
                        symbols
                            .symbol_for_match(index)
                            .is_some_and(|symbol| same_symbol(selected, symbol))
                    })
                    .map(Row::Symbol)
            })
        } else {
            self.row(self.selected).filter(|_| self.selection_moved)
        };
        self.rows.clear();
        let [files, symbol_count, actions] = self.counts();
        self.count = match self.tab {
            Tab::All => {
                self.add_group(Tab::Files, files, Row::File);
                self.add_group(Tab::Symbols, symbol_count, Row::Symbol);
                // Keep a manually selected result visible if a batch pushes it below the fold.
                if let Some(Row::Symbol(index)) = previous
                    && index >= GROUP_LIMIT
                    && let Some(last) = self
                        .rows
                        .iter_mut()
                        .rfind(|row| matches!(row, Row::Symbol(_)))
                {
                    *last = Row::Symbol(index);
                }
                self.add_group(Tab::Actions, actions, Row::Action);
                self.rows.len()
            }
            Tab::Types => {
                if let Some((symbols, _)) = &self.symbols {
                    let symbols = &symbols.read(cx).delegate;
                    for index in 0..symbol_count {
                        if symbols.symbol_for_match(index).is_some_and(|symbol| {
                            matches!(
                                symbol.kind,
                                SymbolKind::Class
                                    | SymbolKind::Struct
                                    | SymbolKind::Enum
                                    | SymbolKind::Interface
                            )
                        }) {
                            self.rows.push(Row::Symbol(index));
                        }
                    }
                }
                self.rows.len()
            }
            Tab::Files => files,
            Tab::Symbols => symbol_count,
            Tab::Actions => actions,
        };
        if self.count == 0 {
            self.preview_target.get_mut().take();
        }
        // Enter confirms the selected row, even while another source is pending.
        // Only an empty list waits for the first result.
        let retained = previous.and_then(|row| match self.tab {
            Tab::All | Tab::Types => self.rows.iter().position(|candidate| *candidate == row),
            Tab::Symbols => match row {
                Row::Symbol(index) => Some(index),
                _ => None,
            },
            _ => (self.selected < self.count).then_some(self.selected),
        });
        self.selection_moved = retained.is_some();
        if retained.is_none() {
            self.selected_symbol = None;
        }
        retained.unwrap_or(usize::from(self.tab == Tab::All && self.count > 0))
    }

    fn source_updated(
        picker: &mut Picker<Self>,
        source: Tab,
        results: Results,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if !picker.delegate.tab.includes(source) {
            return;
        }
        let previous = match source {
            Tab::Files => &mut picker.delegate.file_results,
            Tab::Actions => &mut picker.delegate.action_results,
            Tab::Symbols => &mut picker.delegate.symbol_results,
            Tab::All | Tab::Types => return,
        };
        // A new batch can replace rows even when the symbol limit is already full.
        if *previous == results && source != Tab::Symbols {
            return;
        }
        // Types can change even when the total number of symbols stays the same.
        let was_moved = picker.delegate.selection_moved;
        let count_changed = previous.count != results.count;
        *previous = results;
        let rebuild = count_changed
            || picker.delegate.tab == Tab::Types
            || (source == Tab::Symbols
                && (picker.delegate.selected_symbol.is_some()
                    || picker.delegate.has_pinned_symbol()));
        if rebuild {
            picker.delegate.selected = picker.delegate.rebuild(cx);
        }
        if rebuild || picker.delegate.preview_changed(cx) {
            picker.matches_updated(ScrollBehavior::RevealSelected, window, cx);
            if rebuild && was_moved && !picker.delegate.selection_moved {
                picker.scroll_to_item_index(0);
            }
        } else {
            cx.notify();
        }
        if let Some(secondary) = picker.delegate.pending_confirm.take() {
            picker.delegate.confirm(secondary, window, cx);
        }
    }
}

impl PickerDelegate for SearchDelegate {
    type ListItem = Div;

    fn name() -> &'static str {
        "search everywhere"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Search files, symbols and actions…".into()
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        Some(
            if matches!(self.tab, Tab::Types | Tab::Symbols) && self.query.trim().is_empty() {
                "Type to search project symbols"
            } else if self.is_searching() {
                "Searching…"
            } else {
                "No matches"
            }
            .into(),
        )
    }

    fn match_count(&self) -> usize {
        self.count
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn can_select(&self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) -> bool {
        !matches!(self.row(index), None | Some(Row::Heading(_)))
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.selection_moved = true;
        self.selected = index;
        self.selected_symbol = match self.row(index) {
            Some(Row::Symbol(index)) => self.symbols.as_ref().and_then(|(symbols, _)| {
                symbols.read(cx).delegate.symbol_for_match(index).cloned()
            }),
            _ => None,
        };
        self.pending_confirm = None;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let changed = self.query != query;
        let counts = self.counts();
        self.query = query;
        self.selection_moved = false;
        self.selected_symbol = None;
        self.pending_confirm = None;
        self.file_results = if self.tab.includes(Tab::Files) {
            query_source(&self.files, &self.query, file_matches, window, cx)
        } else {
            Results::default()
        };
        self.action_results = if self.tab.includes(Tab::Actions) {
            query_source(&self.actions, &self.query, action_matches, window, cx)
        } else {
            Results::default()
        };
        self.update_symbols(changed, window, cx);
        self.selected = if changed && self.counts() == counts && !self.has_pinned_symbol() {
            usize::from(self.tab == Tab::All && self.count > 0)
        } else {
            self.rebuild(cx)
        };
        Task::ready(())
    }

    fn finalize_update_matches(
        &mut self,
        _: String,
        _: Duration,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> bool {
        // Picker's confirm_on_update survives query changes. Only replay Enter for this query.
        true
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(row) = self.row(self.selected) else {
            if self.is_searching() {
                self.pending_confirm = Some(secondary);
            }
            return;
        };
        match row {
            Row::Heading(_) => return,
            Row::More(tab, _) => return self.set_tab(tab, window, cx),
            _ => {}
        }
        self.dismissed(window, cx);
        match row {
            Row::File(index) => confirm(&self.files, index, secondary, window, cx),
            Row::Action(index) => confirm(&self.actions, index, secondary, window, cx),
            Row::Symbol(index) => {
                if let Some((symbols, _)) = &self.symbols {
                    confirm(symbols, index, secondary, window, cx);
                }
            }
            _ => {}
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn try_get_preview_data_for_match(&self, cx: &App) -> Option<PreviewUpdate> {
        let target = self.selected_target(cx)?;
        if self.preview_target.borrow().as_ref() == Some(&target) {
            return None;
        }
        let update = target.update();
        self.preview_target.replace(Some(target));
        Some(update)
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Div> {
        // Picker hides render_header when there are no matches. Keep the tabs available.
        let tabs = Tab::ORDER.map(|tab| {
            ToggleButtonSimple::new(
                tab.label(),
                cx.listener(move |picker, _, window, cx| {
                    picker.delegate.set_tab(tab, window, cx);
                }),
            )
        });
        Some(
            v_flex()
                .child(
                    div().p_2().pb_0().child(
                        ToggleButtonGroup::single_row("search-tabs", tabs)
                            .selected_index(self.tab as usize),
                    ),
                )
                .child(
                    h_flex()
                        .h_9()
                        .px_2p5()
                        .child(div().flex_1().child(editor.render(window, cx))),
                )
                .child(Divider::horizontal()),
        )
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Div> {
        let item = match self.row(index)? {
            Row::Heading(tab) => ListSubHeader::new(tab.label())
                .inset(true)
                .into_any_element(),
            Row::More(_, label) => ListItem::new(index)
                .inset(true)
                .toggle_state(selected)
                .child(Label::new(label).color(Color::Muted))
                .into_any_element(),
            Row::File(index) => render(&self.files, index, selected, window, cx)?,
            Row::Symbol(index) => render(&self.symbols.as_ref()?.0, index, selected, window, cx)?,
            Row::Action(index) => render(&self.actions, index, selected, window, cx)?,
        };
        // All measures a single row for the entire list, including two-line symbols.
        Some(
            h_flex()
                .when(self.tab == Tab::All, |row| {
                    let rem_size = window.rem_size();
                    let height = if self.symbol_results.count > 0 {
                        // Symbol names use the buffer font, which doesn't scale with rems.
                        (rems(2.25).to_pixels(rem_size) + TextSize::Editor.pixels(cx))
                            .max(rems(3.25).to_pixels(rem_size))
                    } else {
                        rems(2.).to_pixels(rem_size)
                    };
                    row.h(height)
                })
                .overflow_hidden()
                .child(item),
        )
    }
}

fn file_matches(files: &FileFinderDelegate) -> Results {
    Results {
        count: files.existing_match_count(),
        pending: files.is_updating_matches(),
    }
}

fn action_matches(actions: &CommandPaletteDelegate) -> Results {
    Results {
        count: actions.match_count(),
        pending: actions.is_updating_matches(),
    }
}

fn query_source<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    query: &str,
    matches: fn(&D) -> Results,
    window: &mut Window,
    cx: &mut App,
) -> Results {
    source.update(cx, |picker, cx| {
        let mut results = matches(&picker.delegate);
        if picker.query(cx) != query {
            picker.set_query(query, window, cx);
            results.pending = true;
        }
        results
    })
}

fn render<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    index: usize,
    selected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    source.update(cx, |picker, cx| {
        picker
            .delegate
            .render_match(index, selected, window, cx)
            .map(IntoElement::into_any_element)
    })
}

fn confirm<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    index: usize,
    secondary: bool,
    window: &mut Window,
    cx: &mut App,
) {
    source.update(cx, |picker, cx| {
        picker.delegate.set_selected_index(index, window, cx);
        picker.delegate.confirm(secondary, window, cx);
    });
}
