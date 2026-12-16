#[cfg(test)]
mod tests;

use command_palette::CommandPaletteDelegate;
use file_finder::FileFinderDelegate;
use gpui::{
    AnyElement, App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable,
    Render, Subscription, Task, WeakEntity, Window, actions,
};
use language::SymbolKind;
use picker::{ErasedEditor, Picker, PickerDelegate};
use project::Project;
use project_symbols::ProjectSymbolsDelegate;
use std::{sync::Arc, time::Duration};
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
                let delegate = SearchDelegate {
                    modal,
                    workspace: handle,
                    _subscriptions: [
                        cx.observe_in(&files, window, |picker, files, window, cx| {
                            if picker.delegate.tab.includes(Tab::Files) {
                                let count = file_matches(&files.read(cx).delegate);
                                if picker.delegate.file_count != count {
                                    picker.delegate.file_count = count;
                                    SearchDelegate::results_changed(picker, window, cx);
                                } else {
                                    cx.notify();
                                }
                            }
                        }),
                        cx.observe_in(&actions, window, |picker, actions, window, cx| {
                            if picker.delegate.tab.includes(Tab::Actions) {
                                let count = action_matches(&actions.read(cx).delegate);
                                if picker.delegate.action_count != count {
                                    picker.delegate.action_count = count;
                                    SearchDelegate::results_changed(picker, window, cx);
                                } else {
                                    cx.notify();
                                }
                            }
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
                    file_count: None,
                    action_count: None,
                    symbol_count: Some(0),
                    rows: Vec::new(),
                    count: 0,
                    selected: 0,
                    selection_moved: false,
                    pending_confirm: None,
                };
                Picker::uniform_list(delegate, window, cx)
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
    file_count: Option<usize>,
    action_count: Option<usize>,
    symbol_count: Option<usize>,
    // Only All and Types need an index mapping. Single-source tabs can be arbitrarily long.
    rows: Vec<Row>,
    count: usize,
    selected: usize,
    selection_moved: bool,
    pending_confirm: Option<bool>,
}

impl SearchDelegate {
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
        let needed = self.tab.includes(Tab::Symbols) && !self.query.trim().is_empty();
        if !query_changed
            && needed
            && (self.symbol_delay.is_some()
                || self
                    .symbols
                    .as_ref()
                    .is_some_and(|(picker, _)| picker.read(cx).query(cx) == self.query))
        {
            return;
        }
        self.symbol_count = (!needed).then_some(0);
        if self.symbol_delay.take().is_none()
            && let Some((symbols, _)) = &self.symbols
            && !symbols.read(cx).query(cx).is_empty()
        {
            // Replacing the hidden picker's query drops the old request immediately,
            // rather than letting it run through the next debounce interval.
            symbols.update(cx, |picker, cx| picker.set_query("", window, cx));
        }
        if !needed {
            return;
        }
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
                                if picker.delegate.tab.includes(Tab::Symbols)
                                    && picker.delegate.symbol_delay.is_none()
                                    && !symbols.read(cx).delegate.is_updating_matches()
                                {
                                    let count = Some(symbols.read(cx).delegate.match_count());
                                    if picker.delegate.symbol_count != count {
                                        picker.delegate.symbol_count = count;
                                        SearchDelegate::results_changed(picker, window, cx);
                                    }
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

    fn rebuild(&mut self, cx: &App) -> usize {
        let previous = self.row(self.selected).filter(|_| self.selection_moved);
        self.rows.clear();
        let files = self.file_count.unwrap_or_default();
        let actions = self.action_count.unwrap_or_default();
        let symbol_count = self.symbol_count.unwrap_or_default();
        self.count = match self.tab {
            Tab::All => {
                self.add_group(Tab::Files, files, Row::File);
                self.add_group(Tab::Symbols, symbol_count, Row::Symbol);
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
        // A late group can move an explicitly selected row. With no navigation,
        // Enter should still land on the first result, regardless of arrival order.
        let retained = previous.and_then(|row| match self.tab {
            Tab::All | Tab::Types => self.rows.iter().position(|candidate| *candidate == row),
            _ => (self.selected < self.count).then_some(self.selected),
        });
        self.selection_moved = retained.is_some();
        retained.unwrap_or(usize::from(self.tab == Tab::All && self.count > 0))
    }

    fn results_changed(
        picker: &mut Picker<Self>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let selected = picker.delegate.rebuild(cx);
        if picker.delegate.selection_moved {
            picker.set_selected_index(selected, None, true, window, cx);
        } else {
            picker.delegate.selected = selected;
        }
        cx.notify();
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
            } else if self.file_count.is_none()
                || self.action_count.is_none()
                || self.symbol_count.is_none()
            {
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

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selection_moved = true;
        self.selected = index;
        self.pending_confirm = None;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let changed = self.query != query;
        self.query = query;
        self.selection_moved = false;
        self.pending_confirm = None;
        self.file_count = if self.tab.includes(Tab::Files) {
            query_source(&self.files, &self.query, file_matches, window, cx)
        } else {
            Some(0)
        };
        self.action_count = if self.tab.includes(Tab::Actions) {
            query_source(&self.actions, &self.query, action_matches, window, cx)
        } else {
            Some(0)
        };
        self.update_symbols(changed, window, cx);
        self.selected = self.rebuild(cx);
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
        if !self.selection_moved && self.file_count.is_none() {
            self.pending_confirm = Some(secondary);
            return;
        }
        let Some(row) = self.row(self.selected) else {
            if self.action_count.is_none() || self.symbol_count.is_none() {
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
        // Symbols include a second line for their location. Uniform lists measure one row.
        Some(h_flex().h(rems(3.25)).overflow_hidden().child(item))
    }
}

fn file_matches(files: &FileFinderDelegate) -> Option<usize> {
    (!files.is_updating_matches()).then(|| files.existing_match_count())
}

fn action_matches(actions: &CommandPaletteDelegate) -> Option<usize> {
    (!actions.is_updating_matches()).then(|| actions.match_count())
}

fn query_source<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    query: &str,
    count: fn(&D) -> Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Option<usize> {
    source.update(cx, |picker, cx| {
        if picker.query(cx) != query {
            picker.set_query(query, window, cx);
            None
        } else {
            count(&picker.delegate)
        }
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
