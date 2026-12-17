use super::{Row, SearchDelegate};
use gpui::{AnyElement, App, Entity, IntoElement, Window};
use picker::{HighlightedTextBuilder, PreviewBackend, PreviewLayout, PreviewUpdate};
use project::{Project, Symbol};
use std::{path::PathBuf, sync::Arc};
use ui::{Label, prelude::*};

pub(super) struct SearchPreview {
    project: Entity<Project>,
    editor: Entity<Option<Arc<dyn PreviewBackend>>>,
}

impl SearchPreview {
    pub(super) fn new(project: Entity<Project>, cx: &mut App) -> Self {
        Self {
            project,
            editor: cx.new(|_| None),
        }
    }
}

impl PreviewBackend for SearchPreview {
    fn update(&self, update: PreviewUpdate, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |editor, cx| {
            editor
                .get_or_insert_with(|| {
                    picker_preview::editor_preview(self.project.clone(), window, cx)
                })
                .update(update, window, cx);
        });
    }

    fn render(&self, layout: PreviewLayout, cx: &mut App) -> AnyElement {
        match self.editor.read(cx).clone() {
            Some(editor) => editor.render(layout, cx),
            None => h_flex()
                .size_full()
                .justify_center()
                .child(Label::new("No results to preview").color(Color::Muted))
                .into_any_element(),
        }
    }

    fn adjust_to_new_size(&self, window: &mut Window, cx: &mut App) {
        if let Some(editor) = self.editor.read(cx).clone() {
            editor.adjust_to_new_size(window, cx);
        }
    }

    fn clear(&self, cx: &mut App) {
        if let Some(editor) = self.editor.read(cx).clone() {
            editor.clear(cx);
        }
    }
}

pub(super) enum PreviewTarget {
    File(PathBuf),
    Symbol(Symbol),
    Unavailable,
}

impl PartialEq for PreviewTarget {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(left), Self::File(right)) => left == right,
            (Self::Symbol(left), Self::Symbol(right)) => {
                left.path == right.path
                    && left.range() == right.range()
                    && (left.range().is_some() || left.name == right.name)
            }
            (Self::Unavailable, Self::Unavailable) => true,
            _ => false,
        }
    }
}

impl PreviewTarget {
    pub(super) fn update(&self) -> PreviewUpdate {
        match self {
            Self::File(path) => PreviewUpdate::from_path(path.clone()),
            Self::Symbol(symbol) => PreviewUpdate::from_symbol(symbol.clone()),
            Self::Unavailable => {
                // None would leave the previous row's load running.
                let mut message = HighlightedTextBuilder::default();
                message.push_plain("No preview available");
                PreviewUpdate::message(message.build())
            }
        }
    }
}

impl SearchDelegate {
    pub(super) fn selected_target(&self, cx: &App) -> Option<PreviewTarget> {
        let target = match self.row(self.selected)? {
            Row::File(index) => self
                .files
                .read(cx)
                .delegate
                .path_for_match(index, cx)
                .map(PreviewTarget::File),
            Row::Symbol(index) => self
                .symbols
                .as_ref()?
                .0
                .read(cx)
                .delegate
                .symbol_for_match(index)
                .cloned()
                .map(PreviewTarget::Symbol),
            _ => None,
        };
        Some(target.unwrap_or(PreviewTarget::Unavailable))
    }

    pub(super) fn preview_changed(&self, cx: &App) -> bool {
        let previous = self.preview_target.borrow();
        previous.is_some() && *previous != self.selected_target(cx)
    }
}
