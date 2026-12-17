mod comments;
mod review;
mod reviewers;
#[cfg(test)]
mod tests;

use std::{collections::VecDeque, sync::Arc};

use anyhow::{Result, ensure};
use buffer_diff::BufferDiff;
use editor::{Editor, EditorMode};
use git::{Oid, pull_requests::*, repository::RepoPath, status::StatusCode};
use gpui::{AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable, Task, uniform_list};
use language::{Buffer, LanguageRegistry, LineEnding};
use multi_buffer::MultiBuffer;
use ui::prelude::*;
use workspace::Item;

use crate::loader::{Session, Switched};

#[derive(Default)]
struct BlobStore {
    blobs: VecDeque<(Oid, Arc<str>)>,
    revisions: VecDeque<((Oid, RepoPath), Oid)>,
}

impl BlobStore {
    fn read(
        store: &Entity<Self>,
        session: &Session,
        revision: Oid,
        path: &RepoPath,
        blob: Option<Oid>,
        cx: &mut AsyncWindowContext,
    ) -> Task<Result<Arc<str>>> {
        let key = (revision, path.clone());
        let cached = store.read_with(cx, |store, _| {
            let sha = blob.or_else(|| {
                store
                    .revisions
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, id)| *id)
            })?;
            store
                .blobs
                .iter()
                .find(|(id, _)| *id == sha)
                .map(|(_, text)| text.clone())
        });
        if let Some(text) = cached {
            return Task::ready(Ok(text));
        }
        let store = store.clone();
        let session = session.clone();
        cx.spawn(async move |cx| {
            let path = key.1.clone();
            let (id, text) = cx
                .background_spawn(async move {
                    let (id, mut text) = session
                        .host()?
                        .file_content(
                            &session.target.remote,
                            revision,
                            &path,
                            Some(&session.token),
                            session.client.as_ref(),
                        )
                        .await?;
                    ensure!(
                        blob.is_none_or(|sha| sha == id),
                        "This pull request changed. Reopen it to refresh the diff."
                    );
                    ensure!(
                        text.len() <= 2 * 1024 * 1024 && !text.contains('\0'),
                        "Binary or large file"
                    );
                    LineEnding::normalize(&mut text);
                    anyhow::Ok((id, Arc::<str>::from(text)))
                })
                .await?;
            store.update(cx, |store, _| {
                if store.revisions.len() == 64 {
                    store.revisions.pop_front();
                }
                store.revisions.push_back((key, id));
                if !store.blobs.iter().any(|(sha, _)| *sha == id) {
                    if store.blobs.len() == 16 {
                        store.blobs.pop_front();
                    }
                    store.blobs.push_back((id, text.clone()));
                }
            });
            Ok(text)
        })
    }
}

struct Changes {
    detail: PullRequestDetail,
    base: Oid,
    files: Vec<PullRequestFile>,
    header: SharedString,
    labels: Vec<(SharedString, SharedString)>,
    threads: comments::Threads,
    comment_error: Option<SharedString>,
}

impl Changes {
    fn update_labels(&mut self) {
        let detail = &self.detail;
        let author = detail.summary.author.as_deref().unwrap_or("Unknown author");
        let state = match detail.summary.state {
            PullRequestState::Open if detail.summary.draft => "Draft",
            PullRequestState::Open => "Open",
            PullRequestState::Closed => "Closed",
            PullRequestState::Merged => "Merged",
        };
        let changed = self
            .files
            .iter()
            .filter(|file| file.status != StatusCode::Unmodified)
            .count();
        self.header = format!(
            "{author} · {} → {} · {state} · {changed} file{}",
            detail.source_branch,
            detail.target_branch,
            if changed == 1 { "" } else { "s" }
        )
        .into();
        self.labels = self
            .files
            .iter()
            .map(|file| {
                let mut stats = format!("+{} −{}", file.diff_stat.added, file.diff_stat.deleted);
                if let Some(threads) = self.threads.get(&file.path) {
                    let count = threads.len();
                    stats.push_str(&format!(
                        " · {count} thread{}",
                        if count == 1 { "" } else { "s" }
                    ));
                }
                (file.path.as_unix_str().to_owned().into(), stats.into())
            })
            .collect();
    }

    async fn load(session: Session, number: u32) -> Result<Self> {
        let host = session.host()?;
        let remote = &session.target.remote;
        let token = Some(session.token.as_str());
        let client = session.client.as_ref();
        let detail = host.get_pull_request(remote, number, token, client).await?;
        let base = host.merge_base(remote, &detail, token, client).await?;
        let mut files = Vec::new();
        let mut cursor = None;
        for _ in 0..100 {
            let mut page = host
                .pull_request_files(remote, number, cursor.as_ref(), token, client)
                .await?;
            for file in &mut page.items {
                file.patch = None;
            }
            files.extend(page.items);
            cursor = page.next_page;
            if cursor.is_none() {
                let (threads, comment_error) = match comments::load(&session, number).await {
                    Ok(threads) => (threads, None),
                    Err(error) => (
                        Default::default(),
                        Some(format!("Could not load comments: {error}").into()),
                    ),
                };
                comments::include_files(&threads, &mut files);
                let mut changes = Self {
                    detail,
                    base,
                    files,
                    header: SharedString::default(),
                    labels: Vec::new(),
                    threads,
                    comment_error,
                };
                changes.update_labels();
                return Ok(changes);
            }
        }
        anyhow::bail!("Too many changed files")
    }
}

pub(super) struct PullRequestView {
    focus: FocusHandle,
    session: Session,
    number: u32,
    title: SharedString,
    languages: Arc<LanguageRegistry>,
    store: Entity<BlobStore>,
    changes: Option<Changes>,
    selected: usize,
    editor: Option<Entity<Editor>>,
    error: Option<SharedString>,
    request: Task<()>,
    composer: Option<(ReviewAction, Option<Entity<Editor>>)>,
    submitting: Option<Task<()>>,
    message: Option<SharedString>,
}

impl PullRequestView {
    pub fn open(
        session: &Session,
        number: u32,
        workspace: &mut workspace::Workspace,
        window: &mut Window,
        cx: &mut Context<workspace::Workspace>,
    ) -> Entity<Self> {
        let existing = workspace.items_of_type::<Self>(cx).find(|item| {
            let view = item.read(cx);
            view.number == number
                && view.session.target.origin == session.target.origin
                && view.session.target.remote == session.target.remote
                && view.session.login == session.login
                && (view.changes.is_some() || view.error.is_none())
        });
        if let Some(view) = existing {
            workspace.activate_item(&view, true, true, window, cx);
            return view;
        }
        let languages = workspace.project().read(cx).languages().clone();
        let view = cx.new(|cx| Self::new(session.clone(), number, languages, window, cx));
        workspace.add_item_to_center(Box::new(view.clone()), window, cx);
        view
    }

    fn new(
        session: Session,
        number: u32,
        languages: Arc<LanguageRegistry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = format!("{} #{number}", session.target.label).into();
        // Don't submit a draft under a different identity after switching accounts.
        cx.subscribe(&session.accounts, |view, _, event: &Switched, cx| {
            if view.session.target.origin == event.origin && view.session.login != event.login {
                view.request = Task::ready(());
                if view.composer.is_none() {
                    view.submitting = None;
                    view.message = None;
                } else if view.submitting.is_some() {
                    view.message = Some(format!("Submitting as {}…", view.session.login).into());
                }
                view.changes = None;
                view.editor = None;
                if let Some((_, Some(input))) = &view.composer {
                    input.update(cx, |input, _| input.set_read_only(true));
                }
                view.error = Some("Account changed. Reopen this pull request to continue.".into());
                cx.notify();
            }
        })
        .detach();
        let request = cx.spawn_in(window, {
            let session = session.clone();
            async move |this, cx| {
                let result = cx.background_spawn(Changes::load(session, number)).await;
                if let Some(view) = this.upgrade() {
                    view.update_in(cx, |view, window, cx| {
                        match result {
                            Ok(changes) => {
                                view.changes = Some(changes);
                                view.select(0, window, cx);
                            }
                            Err(error) => view.error = Some(error.to_string().into()),
                        }
                        cx.notify();
                    })
                    .ok();
                }
            }
        });
        Self {
            focus: cx.focus_handle(),
            session,
            number,
            title,
            languages,
            store: cx.new(|_| BlobStore::default()),
            changes: None,
            selected: 0,
            editor: None,
            error: None,
            request,
            composer: None,
            submitting: None,
            message: None,
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(changes) = &self.changes else { return };
        let Some(file) = changes.files.get(index).cloned() else {
            return;
        };
        self.editor = None;
        self.error = None;
        self.selected = index;
        let store = self.store.clone();
        let session = self.session.clone();
        let languages = self.languages.clone();
        let base = changes.base;
        let head = changes.detail.head_sha;
        let threads = changes.threads.get(&file.path).cloned().unwrap_or_default();
        self.request = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let before = (!matches!(file.status, StatusCode::Added | StatusCode::Unmodified))
                    .then(|| {
                        BlobStore::read(
                            &store,
                            &session,
                            base,
                            file.previous_path.as_ref().unwrap_or(&file.path),
                            None,
                            cx,
                        )
                    });
                let after = (file.status != StatusCode::Deleted)
                    .then(|| BlobStore::read(&store, &session, head, &file.path, file.blob_id, cx));
                let old = match before {
                    Some(task) => Some(task.await?),
                    None => None,
                };
                let new = match after {
                    Some(task) => task.await?,
                    None => Arc::default(),
                };
                let language = languages
                    .load_language_for_file_path(file.path.as_std_path())
                    .await
                    .ok();
                let buffer = cx.new(|cx| {
                    let mut buffer = Buffer::local(new.as_ref(), cx);
                    buffer.set_virtual_document_name(file.path.as_unix_str().to_owned(), cx);
                    buffer.set_language_async(language.clone(), cx);
                    buffer
                });
                let text = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
                let diff = cx.new(|cx| BufferDiff::new(&text, language, Some(languages), cx));
                let old = if file.status == StatusCode::Unmodified {
                    Some(new)
                } else {
                    old
                };
                diff.update(cx, |diff, cx| diff.set_base_text(old, text, cx))
                    .await;
                Ok::<_, anyhow::Error>(cx.new(|cx| {
                    let mut multibuffer = MultiBuffer::singleton(buffer, cx);
                    multibuffer.add_diff(diff, cx);
                    multibuffer.set_all_diff_hunks_expanded(cx);
                    multibuffer
                }))
            }
            .await;
            let (buffer, error) = match result {
                Ok(buffer) => (buffer, None),
                Err(error) if !threads.is_empty() => {
                    let buffer = cx.new(|cx| Buffer::local("", cx));
                    (
                        cx.new(|cx| MultiBuffer::singleton(buffer, cx)),
                        Some(error.to_string().into()),
                    )
                }
                Err(error) => {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            view.error = Some(error.to_string().into());
                            cx.notify();
                        });
                    }
                    return;
                }
            };
            let snapshot = buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx));
            let view = this.clone();
            let blocks = cx
                .background_spawn(async move { comments::blocks(&snapshot, threads, view) })
                .await;
            if let Some(view) = this.upgrade() {
                view.update_in(cx, |view, window, cx| {
                    view.error = error;
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::new(EditorMode::full(), buffer, None, window, cx);
                        editor.set_read_only(true);
                        editor.insert_blocks(blocks, None, cx);
                        editor
                    });
                    cx.subscribe(&editor, |_, _, event, cx| {
                        if matches!(event, editor::EditorEvent::SelectionsChanged { .. }) {
                            cx.notify();
                        }
                    })
                    .detach();
                    view.editor = Some(editor);
                    cx.notify();
                })
                .ok();
            }
        });
        cx.notify();
    }
}

impl EventEmitter<()> for PullRequestView {}
impl Focusable for PullRequestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Item for PullRequestView {
    type Event = ();
    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.clone()
    }
    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::PullRequest))
    }
}

impl Render for PullRequestView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().colors().editor_background);
        let Some(changes) = &self.changes else {
            let draft = self.composer.as_ref().and_then(|(_, input)| input.clone());
            return root
                .child(Label::new(
                    self.error
                        .clone()
                        .unwrap_or_else(|| "Loading pull request…".into()),
                ))
                .when_some(self.message.clone(), |this, message| {
                    this.child(Label::new(message))
                })
                .children(draft);
        };
        let detail = &changes.detail;
        let count = changes.files.len();
        let view = cx.weak_entity();
        root.child(
            v_flex()
                .p_3()
                .gap_1()
                .w_full()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Label::new(detail.summary.title.clone())
                        .size(LabelSize::Large)
                        .weight(gpui::FontWeight::SEMIBOLD),
                )
                .child(Label::new(changes.header.clone()).color(Color::Muted))
                .when_some(
                    changes
                        .comment_error
                        .clone()
                        .or_else(|| self.editor.as_ref().and(self.error.clone())),
                    |this, error| this.child(Label::new(error).color(Color::Warning)),
                )
                .when(!detail.body.is_empty(), |this| {
                    this.child(
                        div()
                            .id("description")
                            .overflow_y_scroll()
                            .max_h(rems(9.))
                            .child(detail.body.clone()),
                    )
                })
                .child(self.review_bar(detail, cx))
                .when_some(self.message.clone(), |this, message| {
                    this.child(Label::new(message).color(Color::Muted))
                }),
        )
        .child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(
                    uniform_list("files", count, move |range, _, cx| {
                        let Some(entity) = view.upgrade() else {
                            return Vec::new();
                        };
                        let view = entity.read(cx);
                        let Some(changes) = &view.changes else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|index| {
                                let (path, stats) = changes.labels.get(index)?;
                                let entity = entity.clone();
                                Some(
                                    v_flex()
                                        .id(index)
                                        .p_2()
                                        .w_full()
                                        .cursor_pointer()
                                        .when(index == view.selected, |this| {
                                            this.bg(cx.theme().colors().element_selected)
                                        })
                                        .hover(|style| style.bg(cx.theme().colors().element_hover))
                                        .child(Label::new(path.clone()).truncate_start())
                                        .child(
                                            Label::new(stats.clone())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .on_click(move |_, window, cx| {
                                            entity.update(cx, |view, cx| {
                                                view.select(index, window, cx)
                                            })
                                        }),
                                )
                            })
                            .collect()
                    })
                    .w(rems(15.))
                    .h_full()
                    .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .map(|this| match &self.editor {
                            Some(editor) => this.child(editor.clone()),
                            None => {
                                this.child(Label::new(self.error.clone().unwrap_or_else(|| {
                                    if count == 0 {
                                        "No changed files".into()
                                    } else {
                                        "Loading diff…".into()
                                    }
                                })))
                            }
                        }),
                ),
        )
    }
}
