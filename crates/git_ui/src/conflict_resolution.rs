use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use editor::{Editor, EditorEvent};
use git::repository::{
    ConflictResolution, ConflictStages, ConflictStagesTooLarge, GitOperation, OperationOutcome,
    RepoPath,
};
use gpui::{App, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Task, actions};
use project::{
    Project, ProjectItem,
    git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{
    Toast, Workspace,
    item::{Item, ItemBufferKind, ItemEvent, SaveOptions},
    notifications::NotificationId,
};

mod merge_editor;
mod merge_tool;
mod render;
#[cfg(test)]
mod tests;

pub(super) use merge_editor::MergeControls;
use merge_editor::{MergeEditor, MergeView, SidePanes};
pub use merge_tool::open_merge_tool;

actions!(
    git,
    [
        /// Opens the conflict resolution tab for the active local repository.
        ResolveConflicts
    ]
);

pub(super) fn resolve_button(project: &Project) -> Option<Button> {
    project.is_local().then(|| {
        Button::new("resolve-conflicts", "Resolve")
            .size(ButtonSize::Compact)
            .on_click(|_, window, cx| {
                cx.stop_propagation();
                window.dispatch_action(Box::new(ResolveConflicts), cx);
            })
    })
}

pub(super) fn register(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let project = workspace.project().read(cx);
    if !project.is_local() {
        return;
    }
    let store = project.git_store().clone();
    workspace.register_action(|workspace, _: &ResolveConflicts, window, cx| {
        if let Some(repository) = workspace.project().read(cx).active_repository(cx) {
            open(workspace, repository, window, cx);
        } else {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<ResolveConflicts>(),
                    "No active Git repository.",
                )
                .autohide(),
                cx,
            );
        }
    });

    let mut notified = HashMap::default();
    for repository in store
        .read(cx)
        .repositories()
        .values()
        .filter(|repository| repository.read(cx).merge.operation.is_some())
        .cloned()
        .collect::<Vec<_>>()
    {
        update_notification(workspace, &repository, &mut notified, cx);
    }
    cx.subscribe(&store, move |workspace, store, event, cx| match event {
        GitStoreEvent::RepositoryUpdated(id, RepositoryEvent::StatusesChanged, _) => {
            if let Some(repository) = store.read(cx).repositories().get(id).cloned() {
                update_notification(workspace, &repository, &mut notified, cx);
            }
        }
        GitStoreEvent::RepositoryRemoved(id) => {
            if notified.remove(id).is_some() {
                workspace.dismiss_notification(&notification_id(*id), cx);
            }
        }
        _ => {}
    })
    .detach();
}

fn notification_id(id: RepositoryId) -> NotificationId {
    NotificationId::composite::<ResolveConflicts>(id.0)
}

fn operation_name(operation: GitOperation) -> &'static str {
    match operation {
        GitOperation::Merge => "Merge",
        GitOperation::CherryPick => "Cherry-pick",
        GitOperation::Revert => "Revert",
        GitOperation::Rebase => "Rebase",
    }
}

fn update_notification(
    workspace: &mut Workspace,
    repository: &Entity<Repository>,
    notified: &mut HashMap<RepositoryId, GitOperation>,
    cx: &mut Context<Workspace>,
) {
    let snapshot = repository.read(cx);
    let id = snapshot.id;
    let operation = snapshot.merge.operation;
    let conflicted = snapshot.status_summary().conflict > 0;
    let previous = notified.get(&id).copied();
    if previous != operation {
        notified.remove(&id);
    }
    if previous.is_some() && (!conflicted || previous != operation) {
        workspace.dismiss_notification(&notification_id(id), cx);
    }
    if let Some(operation) = operation
        && conflicted
        && previous != Some(operation)
    {
        notified.insert(id, operation);
        let message = format!(
            "{} stopped on conflicts in {}.",
            operation_name(operation),
            repository.read(cx).display_name()
        );
        let handle = cx.weak_entity();
        let repository = repository.downgrade();
        workspace.show_toast(
            Toast::new(notification_id(id), message).on_click("Resolve", move |window, cx| {
                if let Some(repository) = repository.upgrade() {
                    handle
                        .update(cx, |workspace, cx| open(workspace, repository, window, cx))
                        .log_err();
                }
            }),
            cx,
        );
    }
}

pub(super) fn open(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.dismiss_notification(&notification_id(repository.read(cx).id), cx);
    let existing = workspace
        .items_of_type::<ConflictResolutionView>(cx)
        .find(|view| view.read(cx).repository == repository);
    if let Some(view) = existing {
        workspace.activate_item(&view, true, true, window, cx);
    } else {
        let view =
            cx.new(|cx| ConflictResolutionView::new(workspace.project().clone(), repository, cx));
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }
}

// ConflictSet only recognizes complete blocks. A lone separator can be a
// Markdown heading underline.
fn is_marker(line: &str) -> bool {
    line.starts_with("<<<<<<<") || line.starts_with(">>>>>>>") || line.starts_with("|||||||")
}

fn marker_line(text: &language::Rope) -> Option<usize> {
    let mut lines = text.chunks().lines();
    let mut number = 0;
    while let Some(line) = lines.next() {
        number += 1;
        if is_marker(line) {
            return Some(number);
        }
    }
    None
}

enum Preview {
    Text(SharedString),
    WholeFile(SharedString),
    Failed(SharedString),
}

impl Preview {
    fn from_stages(
        stages: Result<ConflictStages>,
    ) -> Result<(SharedString, merge_editor::Stages<Vec<u8>>, bool), Self> {
        let stages = match stages {
            Ok(stages) => stages,
            Err(error) if error.is::<ConflictStagesTooLarge>() => {
                return Err(Self::WholeFile(
                    "File too large to preview. Choose a whole file version.".into(),
                ));
            }
            Err(error) => {
                return Err(Self::Failed(
                    format!("Could not load conflict stages: {error:#}").into(),
                ));
            }
        };
        if stages.ours.is_none() && stages.theirs.is_none() {
            return Err(Self::Failed(
                "No file versions available. Check the index for a submodule conflict.".into(),
            ));
        }
        let size = |content: &Option<Vec<u8>>| match content {
            Some(bytes) => format!("{} B", bytes.len()),
            None => "absent".to_string(),
        };
        let summary = format!(
            "Base: {}   ·   Ours: {}   ·   Theirs: {}",
            size(&stages.base),
            size(&stages.ours),
            size(&stages.theirs)
        );
        if stages.is_binary {
            Err(Self::WholeFile(
                format!("Binary file   ·   {summary}").into(),
            ))
        } else if let (Some(ours), Some(theirs)) = (stages.ours, stages.theirs) {
            Ok((
                summary.into(),
                ([ours, theirs], stages.base),
                stages.uses_binary_merge,
            ))
        } else {
            Err(Self::WholeFile(
                format!("{summary}. Choosing the absent side deletes the file.").into(),
            ))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OperationAction {
    Continue,
    Skip,
    Abort,
}

struct ConflictResolutionView {
    project: Entity<Project>,
    repository: Entity<Repository>,
    focus_handle: FocusHandle,
    files: Vec<RepoPath>,
    refresh_files: bool,
    selected: Option<RepoPath>,
    preview: Option<Preview>,
    load: Option<Task<()>>,
    editors: HashMap<RepoPath, Entity<MergeView>>,
    mutation: Option<Task<()>>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl ConflictResolutionView {
    fn new(
        project: Entity<Project>,
        repository: Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut operation = repository.read(cx).merge.operation;
        let mut head = repository.read(cx).merge.operation_head.clone();
        let subscription = cx.subscribe(&repository, move |this, repository, event, cx| {
            if !matches!(event, RepositoryEvent::StatusesChanged) {
                return;
            }
            let snapshot = repository.read(cx);
            let changed =
                operation != snapshot.merge.operation || head != snapshot.merge.operation_head;
            operation = snapshot.merge.operation;
            head = snapshot.merge.operation_head.clone();
            if changed {
                this.clear_selection(cx);
            } else if let Some(path) = &this.selected
                && !this.unmerged(path, cx)
            {
                if this.file_dirty(path, cx) {
                    this.show_retained_editor(cx);
                } else {
                    this.clear_selection(cx);
                }
            }
            this.refresh_files = true;
            cx.notify();
        });
        Self {
            project,
            repository,
            focus_handle: cx.focus_handle(),
            files: Vec::new(),
            refresh_files: true,
            selected: None,
            preview: None,
            load: None,
            editors: HashMap::default(),
            mutation: None,
            error: None,
            _subscription: subscription,
        }
    }

    fn unmerged(&self, path: &RepoPath, cx: &App) -> bool {
        self.repository
            .read(cx)
            .status_for_path(path)
            .is_some_and(|entry| entry.status.is_conflicted())
    }

    fn refresh(&mut self, cx: &App) {
        if !std::mem::take(&mut self.refresh_files) {
            return;
        }
        self.files.clear();
        self.files.extend(
            self.repository
                .read(cx)
                .statuses_by_path
                .filter::<_, ()>((), |summary| summary.item_summary.conflict > 0)
                .map(|entry| entry.repo_path.clone()),
        );
        // Staging or aborting outside Zed must not strand an unsaved editor.
        let unmerged_count = self.files.len();
        for (path, editor) in &self.editors {
            if editor.read(cx).is_dirty(cx) && !self.unmerged(path, cx) {
                self.files.push(path.clone());
            }
        }
        self.files[unmerged_count..].sort_unstable();
    }

    fn file_dirty(&self, path: &RepoPath, cx: &App) -> bool {
        self.editors
            .get(path)
            .is_some_and(|editor| editor.read(cx).is_dirty(cx))
    }

    fn release_sides(&mut self, cx: &mut App) {
        self.load = None;
        if let Some(merge) = self
            .selected
            .as_ref()
            .and_then(|path| self.editors.get(path))
        {
            merge.update(cx, |merge, _| merge.sides = None);
        }
    }

    fn clear_selection(&mut self, cx: &mut App) {
        self.release_sides(cx);
        self.preview = None;
        if let Some(path) = self.selected.take()
            && !self.file_dirty(&path, cx)
        {
            self.editors.remove(&path);
        }
    }

    fn show_retained_editor(&mut self, cx: &mut App) {
        self.release_sides(cx);
        self.preview = Some(Preview::Text("No longer conflicted in the index.".into()));
    }

    fn select(&mut self, path: RepoPath, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&path)
            && !matches!(self.preview, Some(Preview::Failed(_)))
        {
            return;
        }
        self.clear_selection(cx);
        self.selected = Some(path.clone());
        self.error = None;
        cx.notify();
        if !self.unmerged(&path, cx) {
            self.show_retained_editor(cx);
            return;
        }
        let repository = self.repository.read(cx);
        let stages = repository.load_conflict_stages(path.clone(), cx);
        let project_path = repository.repo_path_to_project_path(&path, cx);
        let project = self.project.clone();
        let existing = self
            .editors
            .get(&path)
            .map(|merge| merge.read(cx).editor.buffer.clone());
        self.load = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                let (summary, stages, uses_binary_merge) = Preview::from_stages(stages.await)?;
                let buffer = if let Some(buffer) = existing {
                    buffer
                } else if let Some(project_path) = project_path {
                    project
                        .update(cx, |project, cx| project.open_buffer(project_path, cx))
                        .await
                        .map_err(|error| {
                            Preview::WholeFile(format!("Could not open file: {error:#}").into())
                        })?
                } else {
                    return Err(Preview::WholeFile("File outside the project.".into()));
                };
                let (sides, seed) = buffer
                    .read_with(cx, |buffer, cx| {
                        MergeEditor::decode(buffer, stages, uses_binary_merge, cx)
                    })
                    .await;
                Ok((summary, buffer, sides, seed))
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                if this.selected.as_ref() != Some(&path) {
                    return;
                }
                this.load = None;
                cx.notify();
                let (summary, buffer, sides, seed) = match opened {
                    Ok(opened) => opened,
                    Err(preview) => {
                        this.preview = Some(preview);
                        return;
                    }
                };
                this.preview = Some(Preview::Text(summary));
                if !this.editors.contains_key(&path) {
                    if let Some(seed) = seed
                        && this.writable(cx)
                        && this.unmerged(&path, cx)
                        && this.mutation.is_none()
                    {
                        seed.apply(&buffer, cx);
                    }
                    let git = cx.weak_entity();
                    let merge = cx.new(|cx| MergeView::for_git(git, project, buffer, window, cx));
                    let editor = merge.read(cx).editor.result.clone();
                    this.editors.insert(path.clone(), merge);
                    cx.emit(ItemEvent::UpdateTab);
                    let path = path.clone();
                    cx.subscribe(&editor, move |this, _, event, cx| match event {
                        EditorEvent::DirtyChanged | EditorEvent::Saved => {
                            if !this.file_dirty(&path, cx) {
                                if this.selected.as_ref() != Some(&path) {
                                    this.editors.remove(&path);
                                } else if !this.unmerged(&path, cx) {
                                    this.clear_selection(cx);
                                }
                            }
                            if !this.unmerged(&path, cx) {
                                this.refresh_files = true;
                            }
                            cx.emit(ItemEvent::UpdateTab);
                            cx.notify();
                        }
                        EditorEvent::BufferEdited => cx.emit(ItemEvent::Edit),
                        _ => {}
                    })
                    .detach();
                }
                if let Some(merge) = this.editors.get(&path) {
                    merge.update(cx, |merge, cx| {
                        merge.sides = Some(SidePanes::Pending {
                            ropes: sides,
                            queued: false,
                        });
                        cx.notify();
                    });
                }
            })
            .log_err();
        }));
    }

    fn update_dirty_editors(
        &self,
        cx: &mut Context<Self>,
        mut update: impl FnMut(&mut Editor, &mut Context<Editor>) -> Task<Result<()>>,
    ) -> Task<Result<()>> {
        let mut tasks = Vec::new();
        for editor in self.editors.values() {
            if editor.read(cx).is_dirty(cx) {
                let result = editor.read(cx).editor.result.clone();
                tasks.push(result.update(cx, &mut update));
            }
        }
        cx.spawn(async move |_, _| {
            futures::future::try_join_all(tasks).await?;
            Ok(())
        })
    }

    fn writable(&self, cx: &App) -> bool {
        let project = self.project.read(cx);
        project.is_local()
            && !project.is_read_only(cx)
            && project
                .git_store()
                .read(cx)
                .repositories()
                .contains_key(&self.repository.read(cx).id)
    }

    fn notify_mutation(&self, cx: &mut Context<Self>) {
        if let Some(editor) = self
            .selected
            .as_ref()
            .and_then(|path| self.editors.get(path))
        {
            let result = editor.read(cx).editor.result.entity_id();
            App::notify(cx, result);
            App::notify(cx, editor.entity_id());
        }
        cx.notify();
    }

    fn track(&mut self, task: Task<Result<()>>, file: Option<RepoPath>, cx: &mut Context<Self>) {
        self.error = None;
        self.mutation = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.mutation = None;
                this.error = result.err().map(|error| match file {
                    Some(path) if this.selected.as_ref() != Some(&path) => {
                        format!("{}: {error:#}", path.as_unix_str()).into()
                    }
                    _ => format!("{error:#}").into(),
                });
                this.notify_mutation(cx);
            })
            .log_err();
        }));
        self.notify_mutation(cx);
    }

    fn mark_resolved(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.mutation.is_some()
            || !matches!(self.preview, Some(Preview::Text(_)))
            || !self.unmerged(&path, cx)
        {
            return;
        }
        let Some(buffer) = self
            .editors
            .get(&path)
            .map(|merge| merge.read(cx).editor.buffer.clone())
        else {
            return;
        };
        if buffer.read(cx).is_dirty() || buffer.read(cx).has_conflict() {
            self.error = Some("Save your resolution before staging.".into());
            cx.notify();
            return;
        }
        let snapshot = buffer.read(cx).text_snapshot();
        let version = snapshot.version().clone();
        let saved = buffer.read(cx).saved_mtime();
        let absolute_path = self.repository.read(cx).repo_path_to_abs_path(&path);
        let fs = self.project.read(cx).fs().clone();
        let check = cx.background_spawn(async move {
            if let Some(line_number) = marker_line(snapshot.as_rope()) {
                anyhow::bail!("Remove the conflict marker on line {line_number} and save the file, or stage the file from the Git panel if the line is intentional.");
            }
            let metadata = fs
                .metadata(&absolute_path)
                .await?
                .context("File no longer exists")?;
            ensure!(
                Some(metadata.mtime) == saved,
                "File changed on disk. Review it before staging."
            );
            anyhow::Ok(())
        });
        let stage = cx.spawn(async move |this, cx| {
            check.await?;
            this.update(cx, |this, cx| {
                ensure!(
                    this.writable(cx)
                        && this.selected.as_ref() == Some(&path)
                        && this.unmerged(&path, cx),
                    "Conflict changed before staging."
                );
                let current = buffer.read(cx);
                ensure!(
                    current.version() == version
                        && !current.has_unsaved_edits()
                        && !current.has_conflict()
                        && current.saved_mtime() == saved
                        && current.project_path(cx).is_some()
                        && current.project_path(cx)
                            == this
                                .repository
                                .read(cx)
                                .repo_path_to_project_path(&path, cx),
                    "File changed before staging. Check your edits and save again."
                );
                anyhow::Ok(this.repository.update(cx, |repository, cx| {
                    repository.stage_entries(vec![path], cx)
                }))
            })??
            .await
        });
        self.track(stage, self.selected.clone(), cx);
    }

    fn resolve(
        &mut self,
        resolution: ConflictResolution,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.mutation.is_some() || !self.unmerged(&path, cx) || self.file_dirty(&path, cx) {
            return;
        }
        let label = resolution_label(resolution, self.repository.read(cx).merge.operation);
        let confirm = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("{label} for {}?", path.as_unix_str()),
            Some("Git will replace or delete this file and stage the result. Choosing an absent side deletes the file."),
            &[label, "Cancel"],
            cx,
        );
        let task = cx.spawn(async move |this, cx| {
            if confirm.await? != 0 {
                return Ok(());
            }
            let (repository, result) = this.update(cx, |this, cx| {
                ensure!(
                    this.writable(cx)
                        && this.selected.as_ref() == Some(&path)
                        && this.unmerged(&path, cx),
                    "Conflict changed before resolution."
                );
                if let Some(project_path) = this
                    .repository
                    .read(cx)
                    .repo_path_to_project_path(&path, cx)
                    && let Some(buffer) = this.project.read(cx).get_open_buffer(&project_path, cx)
                {
                    ensure!(
                        !buffer.read(cx).is_dirty() && !buffer.read(cx).has_conflict(),
                        "Save or discard your edits before replacing the file."
                    );
                }
                let result = this.repository.update(cx, |repository, cx| {
                    repository.resolve_conflict(path, resolution, cx)
                });
                anyhow::Ok((this.repository.clone(), result))
            })??;
            result.await??;
            repository
                .update(cx, |repository, _| repository.barrier())
                .await?;
            Ok(())
        });
        self.track(task, self.selected.clone(), cx);
    }

    fn can_run(&self, action: OperationAction, cx: &App) -> bool {
        let repository = self.repository.read(cx);
        let Some(operation) = repository.merge.operation else {
            return false;
        };
        self.writable(cx)
            && !self.is_dirty(cx)
            && match action {
                OperationAction::Continue => repository.status_summary().conflict == 0,
                OperationAction::Skip => operation != GitOperation::Merge,
                OperationAction::Abort => true,
            }
    }

    fn check_open_resolutions(&self, cx: &App) -> Result<()> {
        let repository = self.repository.read(cx);
        for path in self.project.read(cx).dirty_buffers(cx) {
            if let Some(path) = repository.project_path_to_repo_path(&path, cx) {
                ensure!(
                    !repository.has_conflict(&path),
                    "Save or discard your edits to {} before proceeding.",
                    path.as_unix_str()
                );
            }
        }
        Ok(())
    }

    fn run_operation(
        &mut self,
        action: OperationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutation.is_some() || !self.can_run(action, cx) {
            return;
        }
        if action != OperationAction::Continue
            && let Err(error) = self.check_open_resolutions(cx)
        {
            self.error = Some(error.to_string().into());
            cx.notify();
            return;
        }
        let repository = self.repository.clone();
        let operation = repository.read(cx).merge.operation;
        let head = repository.read(cx).merge.operation_head.clone();
        let confirm = match action {
            OperationAction::Continue => None,
            OperationAction::Skip => Some(window.prompt(
                gpui::PromptLevel::Warning,
                "Skip this commit and discard its resolutions?",
                None,
                &["Skip", "Cancel"],
                cx,
            )),
            OperationAction::Abort => Some(window.prompt(
                gpui::PromptLevel::Warning,
                "Abort the Git operation and discard its resolutions?",
                None,
                &["Abort", "Cancel"],
                cx,
            )),
        };
        let task = cx.spawn(async move |this, cx| {
            if let Some(confirm) = confirm
                && confirm.await? != 0
            {
                return Ok(());
            }
            let result = this.update(cx, |this, cx| {
                let merge = &repository.read(cx).merge;
                ensure!(
                    merge.operation == operation
                        && merge.operation_head == head
                        && this.can_run(action, cx),
                    "The operation or your edits changed. Check the files and try again."
                );
                this.check_open_resolutions(cx)?;
                anyhow::Ok(repository.update(cx, |repository, cx| match action {
                    OperationAction::Continue => repository.continue_operation(cx),
                    OperationAction::Skip => repository.skip_operation(cx),
                    OperationAction::Abort => repository.abort_operation(cx),
                }))
            })??;
            let outcome = result.await??;
            repository
                .update(cx, |repository, _| repository.barrier())
                .await?;
            if outcome == OperationOutcome::Stopped {
                this.update(cx, |this, cx| {
                    this.clear_selection(cx);
                    this.refresh_files = true;
                })?;
            }
            Ok(())
        });
        self.track(task, None, cx);
    }
}

fn resolution_label(
    resolution: ConflictResolution,
    operation: Option<GitOperation>,
) -> &'static str {
    match (resolution, operation) {
        (ConflictResolution::Ours, Some(GitOperation::Rebase)) => "Use Rebase Target",
        (ConflictResolution::Theirs, Some(GitOperation::Rebase)) => "Use Replayed Commit",
        (ConflictResolution::Ours, _) => "Use Ours",
        (ConflictResolution::Theirs, _) => "Use Theirs",
        (ConflictResolution::Delete, _) => "Delete",
    }
}

impl Focusable for ConflictResolutionView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<ItemEvent> for ConflictResolutionView {}

impl Item for ConflictResolutionView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitMergeConflict).color(Color::Warning))
    }

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        format!(
            "Resolve Conflicts: {}",
            self.repository.read(cx).display_name()
        )
        .into()
    }

    fn deactivated(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.load.is_some() {
            self.clear_selection(cx);
        }
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        visit: &mut dyn FnMut(gpui::EntityId, &dyn ProjectItem),
    ) {
        for editor in self.editors.values() {
            editor.read(cx).for_each_project_item(cx, visit);
        }
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Multibuffer
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editors
            .values()
            .any(|editor| editor.read(cx).is_dirty(cx))
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.editors
            .values()
            .any(|editor| editor.read(cx).has_conflict(cx))
    }

    fn can_save(&self, _: &App) -> bool {
        true
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.update_dirty_editors(cx, |editor, cx| {
            editor.save(options, project.clone(), window, cx)
        })
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.update_dirty_editors(cx, |editor, cx| editor.reload(project.clone(), window, cx))
    }
}
