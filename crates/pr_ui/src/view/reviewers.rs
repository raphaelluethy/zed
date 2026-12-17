use std::collections::BTreeSet;

use gpui::{DismissEvent, WeakEntity};
use picker::{Picker, PickerDelegate};
use ui::{ContextMenu, ListItem, PopoverMenu};
use workspace::Workspace;

use super::*;

struct Reviewers {
    view: WeakEntity<PullRequestView>,
    users: Vec<ReviewerCandidate>,
    matches: Vec<ReviewerCandidate>,
    selected: BTreeSet<ReviewerCandidate>,
    index: usize,
}

impl PullRequestView {
    pub(super) fn author_actions(
        &self,
        detail: &PullRequestDetail,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut actions = Vec::new();
        match detail.summary.state {
            PullRequestState::Open => {
                if !detail.summary.draft {
                    actions.push(("Merge", ReviewAction::Merge { squash: false }));
                    actions.push(("Squash and merge", ReviewAction::Merge { squash: true }));
                }
                actions.push((
                    if detail.summary.draft {
                        "Ready for review"
                    } else {
                        "Convert to draft"
                    },
                    ReviewAction::SetDraft(!detail.summary.draft),
                ));
                actions.push(("Close", ReviewAction::Close));
            }
            PullRequestState::Closed => actions.push(("Reopen", ReviewAction::Reopen)),
            PullRequestState::Merged => return gpui::Empty.into_any_element(),
        }
        let buttons = h_flex().gap_1().flex_wrap().when(
            detail.summary.state == PullRequestState::Open,
            |this| {
                this.child(
                    Button::new("reviewers", "Request reviewers")
                        .disabled(self.composer.is_some() || self.submitting.is_some())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.pick_reviewers(window, cx)),
                        ),
                )
            },
        );
        if detail.summary.author.as_ref() == Some(&self.session.login) {
            return buttons
                .children(actions.into_iter().map(|(label, action)| {
                    Button::new(label, label).on_click(cx.listener(move |this, _, window, cx| {
                        this.compose(action.clone(), window, cx)
                    }))
                }))
                .into_any_element();
        }
        let view = cx.weak_entity();
        buttons
            .child(
                PopoverMenu::new("more-actions")
                    .trigger(Button::new("more", "More").end_icon(Icon::new(IconName::ChevronDown)))
                    .menu(move |window, cx| {
                        Some(ContextMenu::build(window, cx, |mut menu, _, _| {
                            for (label, action) in actions.clone() {
                                let view = view.clone();
                                menu = menu.entry(label, None, move |window, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.compose(action.clone(), window, cx)
                                        });
                                    }
                                });
                            }
                            menu
                        }))
                    }),
            )
            .into_any_element()
    }

    pub(super) fn pick_reviewers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_some() || self.submitting.is_some() {
            return;
        }
        let Some(changes) = &self.changes else { return };
        let author = changes.detail.summary.author.clone();
        let session = self.session.clone();
        self.message = Some("Loading reviewers…".into());
        self.submitting = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut users = Vec::new();
                    let mut cursor = None;
                    for _ in 0..20 {
                        let page = session
                            .host()?
                            .reviewer_candidates(
                                &session.target.remote,
                                cursor.as_ref(),
                                &session.token,
                                session.client.as_ref(),
                            )
                            .await?;
                        users.extend(
                            page.items
                                .into_iter()
                                .filter(|user| Some(&user.login) != author.as_ref()),
                        );
                        cursor = page.next_page;
                        if cursor.is_none() {
                            break;
                        }
                    }
                    ensure!(!users.is_empty(), "No reviewers available");
                    users.sort();
                    users.dedup();
                    anyhow::Ok(users)
                })
                .await;
            if let Some(view) = this.upgrade() {
                view.update_in(cx, |view, window, cx| {
                    view.submitting = None;
                    view.message = None;
                    match result {
                        Ok(users) => {
                            if let Some(workspace) = Workspace::for_window(window, cx) {
                                let delegate = Reviewers {
                                    view: cx.weak_entity(),
                                    users,
                                    matches: Vec::new(),
                                    selected: BTreeSet::new(),
                                    index: 0,
                                };
                                workspace.update(cx, |workspace, cx| {
                                    workspace.toggle_modal(window, cx, |window, cx| {
                                        Picker::uniform_list(delegate, window, cx)
                                    })
                                });
                            }
                        }
                        Err(error) => view.message = Some(error.to_string().into()),
                    }
                    cx.notify();
                })
                .ok();
            }
        }));
        cx.notify();
    }
}

impl PickerDelegate for Reviewers {
    type ListItem = ListItem;
    fn name() -> &'static str {
        "Reviewers"
    }
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.index
    }
    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.index = index;
    }
    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Find reviewers…".into()
    }
    fn supports_multi_select(&self) -> bool {
        true
    }
    fn click_toggles_selection(&self) -> bool {
        true
    }
    fn is_item_selected(&self, index: usize) -> bool {
        self.matches
            .get(index)
            .is_some_and(|user| self.selected.contains(user))
    }
    fn selected_item_count(&self) -> usize {
        self.selected.len()
    }
    fn clear_selection(&mut self, cx: &mut Context<Picker<Self>>) {
        self.selected.clear();
        cx.notify();
    }
    fn toggle_item_selected(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if let Some(user) = self.matches.get(index)
            && !self.selected.remove(user)
        {
            self.selected.insert(user.clone());
        }
        cx.notify();
    }
    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.trim().to_lowercase();
        self.matches = self
            .users
            .iter()
            .filter(|user| user.login.to_lowercase().contains(&query))
            .cloned()
            .collect();
        self.index = 0;
        Task::ready(())
    }
    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<ListItem> {
        Some(
            ListItem::new(index)
                .inset(true)
                .toggle_state(selected)
                .child(Label::new(self.matches.get(index)?.login.clone())),
        )
    }
    fn render_footer(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        Some(
            h_flex()
                .p_2()
                .child(
                    Button::new(
                        "request",
                        format!("Request review ({})", self.selected.len()),
                    )
                    .disabled(self.selected.is_empty())
                    .on_click(cx.listener(|picker, _, window, cx| {
                        picker.delegate.confirm_multi(false, window, cx)
                    })),
                )
                .into_any_element(),
        )
    }
    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.toggle_item_selected(self.index, window, cx);
    }
    fn confirm_multi(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(view) = self.view.upgrade()
            && !self.selected.is_empty()
        {
            let action = ReviewAction::RequestReviewers(self.selected.iter().cloned().collect());
            view.update(cx, |view, cx| view.compose(action, window, cx));
            cx.emit(DismissEvent);
        }
    }
    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {}
}
