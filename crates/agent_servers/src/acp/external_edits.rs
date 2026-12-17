use super::{
    AcpSession, ClientContext, InboundSessionNotification, InboundSessionUpdate, acp, acp_v2,
};
use acp_thread::{AcpThread, AcpThreadEvent, ToolCall, ToolCallContent, ToolCallStatus};
use action_log::ActionLog;
use agent_settings::AgentSettings;
use anyhow::{Context as _, Result, ensure};
use async_lock::Semaphore;
use collections::{HashMap, HashSet};
use futures::{FutureExt, select_biased};
use gpui::{App, AppContext, AsyncApp, Context, Entity, Subscription, Task, WeakEntity};
use language::{Buffer, BufferEvent};
use multi_buffer::MultiBuffer;
use project::{Project, ProjectPath};
use settings::{Settings, SettingsStore};
use std::{
    borrow::Cow,
    cell::RefCell,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use text::{LineEnding, Rope};
use util::{ResultExt, paths::normalize_path};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_REPORTS: usize = 32;
const MAX_PATHS: usize = 64;
const RELOAD_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct ExternalEdits {
    active: Option<Box<Review>>,
    _settings: Subscription,
}

struct Review {
    first_live_entry: usize,
    handled: HashSet<usize>,
    calls: HashMap<usize, Announcement>,
    files: HashMap<PathBuf, PendingFile>,
    opens: Arc<Semaphore>,
    _thread_events: Subscription,
    _thread_release: Subscription,
    _session_release: Subscription,
}

#[derive(Default)]
struct Announcement {
    missing: HashMap<PathBuf, Task<bool>>,
}

struct PendingFile {
    reports: Vec<Report>,
    bytes: usize,
    changed: watch::Sender<()>,
    _task: Task<()>,
}

#[derive(Clone)]
enum Report {
    Legacy(Arc<acp::Diff>),
    Patch {
        hunks: Arc<[(u32, WeakEntity<MultiBuffer>)]>,
        created: bool,
    },
}

impl ExternalEdits {
    pub(super) fn observe(thread: &Entity<AcpThread>, cx: &mut App) -> Option<Entity<Self>> {
        if !thread.read(cx).project().read(cx).is_local() {
            return None;
        }
        Some(cx.new(|cx| {
            let settings = cx.observe_global::<SettingsStore>({
                let thread = thread.downgrade();
                move |this: &mut Self, cx| {
                    if let Some(thread) = thread.upgrade() {
                        this.sync(&thread, cx);
                    }
                }
            });
            let mut this = Self {
                active: None,
                _settings: settings,
            };
            this.sync(thread, cx);
            this
        }))
    }

    fn sync(&mut self, thread: &Entity<AcpThread>, cx: &mut Context<Self>) {
        let enabled =
            AgentSettings::try_get(cx).is_some_and(|settings| settings.review_external_agent_edits);
        if enabled == self.active.is_some() {
            return;
        }
        let log = thread.read(cx).action_log().clone();
        if !enabled {
            self.stop(&log, cx);
            return;
        }
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        self.active = Some(Box::new(Review {
            first_live_entry: thread.read(cx).entries().len(),
            handled: HashSet::default(),
            calls: HashMap::default(),
            files: HashMap::default(),
            opens: Arc::new(Semaphore::new(4)),
            _thread_events: cx.subscribe(thread, |this, _, event, _| {
                if let AcpThreadEvent::EntriesRemoved(range) = event
                    && let Some(review) = &mut this.active
                {
                    review.first_live_entry = review.first_live_entry.min(range.start);
                    review.handled.retain(|&index| index < range.start);
                    review.calls.retain(|&index, _| index < range.start);
                    // One file can combine reports from both retained and removed calls.
                    review.files.clear();
                }
            }),
            _thread_release: cx.observe_release(thread, |this, thread, cx| {
                this.stop(thread.action_log(), cx);
            }),
            _session_release: cx.on_release(move |this, cx| this.stop(&log, cx)),
        }));
    }

    fn stop(&mut self, log: &Entity<ActionLog>, cx: &mut App) {
        if self.active.take().is_some() {
            log.update(cx, |log, cx| log.set_record_user_updates(false, cx));
        }
    }
}

// A file can appear while a permission prompt is open in a sibling session.
pub(super) fn invalidate_absence(
    sessions: &RefCell<HashMap<acp_v2::SessionId, AcpSession>>,
    cx: &mut AsyncApp,
) {
    let reviews = sessions
        .borrow()
        .values()
        .filter_map(|session| session.external_edits.as_ref())
        .filter(|review| review.read_with(cx, |review, _| review.active.is_some()))
        .cloned()
        .collect::<Vec<_>>();
    for review in reviews {
        review.update(cx, |review, _| {
            if let Some(active) = &mut review.active {
                active.calls.clear();
            }
        });
    }
}

pub(super) fn update_v1(
    context: &ClientContext,
    session_id: &acp_v2::SessionId,
    update: &acp::SessionUpdate,
    cx: &mut AsyncApp,
) {
    let id = match update {
        acp::SessionUpdate::ToolCall(call) => &call.tool_call_id,
        acp::SessionUpdate::ToolCallUpdate(update) => &update.tool_call_id,
        _ => return,
    };
    if let Some(review) = capture(&context.sessions, session_id, &id.0, cx) {
        review(cx);
    }
}

pub(super) fn capture_v2<'a>(
    notification: &InboundSessionNotification,
    sessions: &'a RefCell<HashMap<acp_v2::SessionId, AcpSession>>,
    cx: &AsyncApp,
) -> Option<impl FnOnce(&mut AsyncApp) + 'a> {
    let id = match &notification.update {
        InboundSessionUpdate::ToolCallUpdate(update) => &update.tool_call_id,
        InboundSessionUpdate::ToolCallContentChunk(chunk) => &chunk.tool_call_id,
        _ => return None,
    };
    capture(sessions, &notification.session_id, &id.0, cx)
}

fn capture<'a>(
    sessions: &'a RefCell<HashMap<acp_v2::SessionId, AcpSession>>,
    session_id: &acp_v2::SessionId,
    id: &Arc<str>,
    cx: &AsyncApp,
) -> Option<impl FnOnce(&mut AsyncApp) + 'a> {
    let entries = sessions.borrow();
    let session = entries.get(session_id)?;
    let review = session.external_edits.as_ref()?;
    if review.read_with(cx, |this, _| this.active.is_none()) {
        return None;
    }
    let review = review.clone();
    let thread = session.thread.upgrade()?;
    let replaying = session.is_replaying(session_id);
    let id = acp_v2::ToolCallId::new(id.clone());
    Some(move |cx: &mut AsyncApp| {
        thread.update(cx, |thread, cx| {
            review.update(cx, |this, cx| {
                if let Some(active) = &mut this.active {
                    active.process(thread, &id, replaying, sessions, cx);
                }
            });
        });
    })
}

fn permission_pending(
    thread: &AcpThread,
    sessions: &RefCell<HashMap<acp_v2::SessionId, AcpSession>>,
    cx: &App,
) -> bool {
    thread.pending_permission_requests().next().is_some()
        || sessions
            .borrow()
            .iter()
            .filter(|(id, _)| *id != thread.session_id())
            .filter_map(|(_, session)| session.thread.upgrade())
            .any(|thread| {
                thread
                    .read(cx)
                    .pending_permission_requests()
                    .next()
                    .is_some()
            })
}

impl Review {
    fn process(
        &mut self,
        thread: &AcpThread,
        id: &acp_v2::ToolCallId,
        replaying: bool,
        sessions: &RefCell<HashMap<acp_v2::SessionId, AcpSession>>,
        cx: &mut Context<ExternalEdits>,
    ) {
        let Some((index, call)) = thread.tool_call(id) else {
            return;
        };
        if replaying {
            self.first_live_entry = self.first_live_entry.max(index + 1);
            return;
        }
        if index < self.first_live_entry || self.handled.contains(&index) {
            return;
        }
        let mut announcement = self.calls.remove(&index).unwrap_or_default();
        match call.status() {
            ToolCallStatus::Pending
            | ToolCallStatus::InProgress
            | ToolCallStatus::WaitingForConfirmation
            | ToolCallStatus::Paused => {
                if self.calls.len() < MAX_PATHS && !permission_pending(thread, sessions, cx) {
                    announcement.check_paths(call, thread, &self.opens, cx);
                    if !announcement.missing.is_empty() {
                        self.calls.insert(index, announcement);
                    }
                }
                return;
            }
            ToolCallStatus::Completed => {}
            _ => return,
        }
        let mut reports = HashMap::<PathBuf, (Vec<Report>, usize)>::default();
        let mut uncertain = HashSet::default();
        for item in call.content() {
            if let ToolCallContent::LegacyDiff { source, .. } = item {
                let path = normalize_path(&source.path);
                if source.old_text.is_none() && !announcement.was_missing(&path) {
                    uncertain.insert(path);
                    continue;
                }
                let (pending, bytes) = reports.entry(path).or_default();
                *bytes += diff_bytes(source);
                pending.push(Report::Legacy(source.clone()));
            } else if let ToolCallContent::DiffPatch { source, render } = item
                && let Some(patch) = &source.patch
            {
                for file in &render.files {
                    if file.hunks.is_empty() {
                        continue;
                    }
                    if let Some(change) = source.changes.get(file.change_index)
                        && let Some((path, created)) = patch_path(change)
                    {
                        let path = normalize_path(path);
                        if created && !announcement.was_missing(&path) {
                            uncertain.insert(path);
                            continue;
                        }
                        let (pending, bytes) = reports.entry(path).or_default();
                        *bytes += patch.text.len();
                        let mut hunks = file
                            .hunks
                            .iter()
                            .map(|hunk| (hunk.new_row, hunk.buffer.downgrade()))
                            .collect::<Vec<_>>();
                        hunks.sort_by_key(|(row, _)| *row);
                        pending.push(Report::Patch {
                            hunks: hunks.into(),
                            created,
                        });
                    }
                }
            }
        }
        if reports.is_empty() && uncertain.is_empty() {
            // A status-only completion can precede the final content update.
            if !announcement.missing.is_empty() {
                self.calls.insert(index, announcement);
            }
            return;
        }
        self.handled.insert(index);
        for path in uncertain {
            reports.remove(&path);
            self.files.remove(&path);
        }
        for (path, (reports, bytes)) in reports {
            self.enqueue(thread, path, reports, bytes, cx);
        }
    }

    fn enqueue(
        &mut self,
        thread: &AcpThread,
        path: PathBuf,
        reports: Vec<Report>,
        bytes: usize,
        cx: &mut Context<ExternalEdits>,
    ) {
        let project = thread.project();
        if let Some(file) = self.files.get_mut(&path) {
            if file.reports.len() + reports.len() > MAX_REPORTS || file.bytes + bytes > MAX_BYTES {
                self.files.remove(&path);
                log::warn!("Too many pending agent edits to {}", path.display());
                return;
            }
            file.bytes += bytes;
            file.reports.extend(reports);
            file.changed.send(()).log_err();
            return;
        }
        if bytes > MAX_BYTES || reports.len() > MAX_REPORTS || self.files.len() == MAX_PATHS {
            return;
        }
        let Some(project_path) = project.read(cx).project_path_for_absolute_path(&path, cx) else {
            return;
        };
        let (changed, updates) = watch::channel(());
        let deadline = cx.background_executor().timer(RELOAD_TIMEOUT);
        let task = cx.spawn({
            let log = thread.action_log().clone();
            let project = project.clone();
            let path = path.clone();
            let opens = self.opens.clone();
            async move |this, cx| {
                let result = select_biased! {
                    _ = deadline.fuse() => Err(anyhow::anyhow!("timed out waiting for reload")),
                    result = async {
                        let (buffer, root) = open_buffer(&project, project_path, &path, &opens, cx).await?;
                        reconcile(&this, &log, &buffer, &path, root, updates, &opens, cx).await
                    }.fuse() => result,
                };
                if let Err(error) = result {
                    log::warn!("Skipping agent edits to {}: {error:#}", path.display());
                }
                this.update(cx, |this, _| {
                    if let Some(active) = &mut this.active {
                        active.files.remove(&path);
                    }
                })
                .log_err();
            }
        });
        self.files.insert(
            path,
            PendingFile {
                reports,
                bytes,
                changed,
                _task: task,
            },
        );
    }
}

fn diff_bytes(diff: &acp::Diff) -> usize {
    diff.old_text.as_ref().map_or(0, String::len) + diff.new_text.len()
}

impl Announcement {
    fn was_missing(&mut self, path: &Path) -> bool {
        self.missing.remove(path).and_then(FutureExt::now_or_never) == Some(true)
    }

    fn check_paths(
        &mut self,
        call: &ToolCall,
        thread: &AcpThread,
        opens: &Arc<Semaphore>,
        cx: &mut App,
    ) {
        let patches = call.content().iter().filter_map(|item| match item {
            ToolCallContent::DiffPatch { source, .. } => Some(&source.changes),
            _ => None,
        });
        let legacy = call.content().iter().filter_map(|item| match item {
            ToolCallContent::LegacyDiff { source, .. } => Some(source.path.as_path()),
            _ => None,
        });
        for path in call
            .locations
            .iter()
            .filter(|_| *call.kind() == acp_v2::ToolKind::Edit)
            .map(|location| location.path.as_path())
            .chain(legacy)
            .chain(
                patches
                    .flatten()
                    .filter_map(patch_path)
                    .map(|(path, _)| path),
            )
        {
            if self.missing.len() >= MAX_PATHS {
                break;
            }
            let path = normalize_path(path);
            if self.missing.contains_key(&path) {
                continue;
            }
            let project = thread.project().read(cx);
            let Some(project_path) = project.project_path_for_absolute_path(&path, cx) else {
                continue;
            };
            let fs = project.fs().clone();
            if let Some(buffer) = project.get_open_buffer(&project_path, cx)
                && buffer
                    .read(cx)
                    .file()
                    .is_some_and(|file| file.disk_state().exists())
            {
                thread
                    .action_log()
                    .update(cx, |log, cx| log.agent_will_write_file(buffer, cx));
                self.missing.insert(path, Task::ready(false));
            } else {
                self.missing.insert(
                    path.clone(),
                    cx.background_spawn({
                        let opens = opens.clone();
                        async move {
                            let _permit = opens.acquire().await;
                            matches!(fs.metadata(&path).await, Ok(None))
                        }
                    }),
                );
            }
        }
    }
}

async fn check_file(fs: &dyn fs::Fs, path: &Path, root: &Path) -> Result<()> {
    let metadata = fs.metadata(path).await?.context("missing file")?;
    ensure!(
        !metadata.is_dir
            && !metadata.is_fifo
            && !metadata.is_symlink
            && metadata.len <= MAX_BYTES as u64,
        "not a regular file within the review size limit"
    );
    ensure!(
        fs.canonicalize(path)
            .await?
            .starts_with(fs.canonicalize(root).await?),
        "file outside worktree"
    );
    Ok(())
}

async fn open_buffer(
    project: &Entity<Project>,
    project_path: ProjectPath,
    path: &Path,
    opens: &Semaphore,
    cx: &mut AsyncApp,
) -> Result<(Entity<Buffer>, Arc<Path>)> {
    let _permit = opens.acquire().await;
    let (root, fs) = project.read_with(cx, |project, cx| {
        let worktree = project
            .worktree_for_id(project_path.worktree_id, cx)
            .context("worktree closed")?;
        ensure!(worktree.read(cx).is_local(), "not a local worktree");
        anyhow::Ok((worktree.read(cx).abs_path(), project.fs().clone()))
    })?;
    cx.background_spawn({
        let path = path.to_owned();
        let root = root.clone();
        async move { check_file(fs.as_ref(), &path, &root).await }
    })
    .await?;
    let buffer = project
        .update(cx, |project, cx| project.open_buffer(project_path, cx))
        .await?;
    Ok((buffer, root))
}

async fn reconcile(
    this: &WeakEntity<ExternalEdits>,
    log: &Entity<ActionLog>,
    buffer: &Entity<Buffer>,
    path: &Path,
    root: Arc<Path>,
    mut updates: watch::Receiver<()>,
    opens: &Semaphore,
    cx: &mut AsyncApp,
) -> Result<()> {
    let fs = log.read_with(cx, |log, cx| log.project().read(cx).fs().clone());
    let (mut sender, mut reloads) = watch::channel(());
    let _subscription = cx.subscribe(buffer, move |_, event, _| {
        if matches!(event, BufferEvent::Reloaded) {
            sender.send(()).log_err();
        }
    });
    'reconcile: loop {
        drop(updates.borrow());
        drop(reloads.borrow());
        let reports = this
            .read_with(cx, |this, _| {
                this.active
                    .as_ref()?
                    .files
                    .get(path)
                    .map(|file| file.reports.clone())
            })?
            .context("review disabled")?;
        let mut edits = Vec::new();
        for report in reports {
            match report {
                Report::Legacy(diff) => edits.push(Edit::Legacy(diff)),
                Report::Patch { hunks, created } => {
                    select_biased! {
                        result = updates.changed().fuse() => {
                            result?;
                            continue 'reconcile;
                        },
                        result = patch_edits(&hunks, created, &mut edits, cx).fuse() => result?,
                    }
                }
            }
        }
        let permit = opens.acquire().await;
        let (snapshot, encoding) = buffer.read_with(cx, |buffer, _| {
            ensure!(
                buffer.len() <= MAX_BYTES && !buffer.is_dirty(),
                "large or dirty buffer"
            );
            anyhow::Ok((buffer.text_snapshot(), buffer.encoding()))
        })?;
        let version = snapshot.version.clone();
        let can_attribute =
            log.read_with(cx, |log, _| log.can_attribute_disk_write(buffer, &version));
        let (matches_disk, before) = cx
            .background_spawn({
                let path = path.to_owned();
                let fs = fs.clone();
                let root = root.clone();
                async move {
                    check_file(fs.as_ref(), &path, &root).await?;
                    let mut bytes = Vec::new();
                    fs.open_sync(&path)
                        .await?
                        .take(MAX_BYTES as u64 + 1)
                        .read_to_end(&mut bytes)?;
                    ensure!(
                        bytes.len() <= MAX_BYTES,
                        "file grew beyond the review size limit"
                    );
                    let (text, _, errors) = encoding.decode(&bytes);
                    ensure!(!errors, "invalid text encoding");
                    let mut text = text.into_owned();
                    drop(bytes);
                    LineEnding::normalize(&mut text);
                    let matches_disk = snapshot.as_rope().chunks().equals_str(&text);
                    let before = if matches_disk && can_attribute {
                        reverse_edits(text, edits)
                    } else {
                        None
                    };
                    anyhow::Ok((matches_disk, before))
                }
            })
            .await?;
        drop(permit);
        if updates.changed().now_or_never().is_some() || reloads.changed().now_or_never().is_some()
        {
            continue;
        }
        if matches_disk && !can_attribute {
            return Ok(());
        }
        if let Some(before) = before {
            ensure!(
                buffer.read_with(cx, |buffer, cx| buffer
                    .file()
                    .and_then(|file| file.file_system_abs_path(cx))
                    .as_deref()
                    == Some(path)),
                "file moved"
            );
            // AE1 owns the diff queue and validates the captured version at enqueue time.
            drop(log.update(cx, |log, cx| {
                log.agent_wrote_file(buffer.clone(), before, version, cx)
            }));
            return Ok(());
        }
        select_biased! {
            result = updates.changed().fuse() => result?,
            result = reloads.changed().fuse() => result?,
        }
    }
}

fn patch_path(change: &acp_v2::DiffChange) -> Option<(&Path, bool)> {
    match &change.operation {
        acp_v2::DiffChangeOperation::Add(file) => Some((&file.path.0, true)),
        acp_v2::DiffChangeOperation::Modify(file) => Some((&file.path.0, false)),
        _ => None,
    }
}

enum Edit {
    Legacy(Arc<acp::Diff>),
    Hunk {
        row: u32,
        old: Rope,
        new: Rope,
        created: bool,
    },
}

async fn patch_edits(
    hunks: &[(u32, WeakEntity<MultiBuffer>)],
    created: bool,
    edits: &mut Vec<Edit>,
    cx: &mut AsyncApp,
) -> Result<()> {
    for (row, hunk) in hunks {
        let buffer = hunk.upgrade().context("patch replaced")?;
        let current = buffer
            .read_with(cx, |buffer, _| buffer.all_buffers_iter().next())
            .context("missing patch buffer")?;
        let buffer_id = current.read_with(cx, |buffer, _| buffer.remote_id());
        let diff = if let Some(diff) = buffer.read_with(cx, |buffer, _| buffer.diff_for(buffer_id))
        {
            diff
        } else {
            let (mut sender, mut receiver) = watch::channel(());
            let _subscription = cx.subscribe(&buffer, move |_, event, _| {
                if matches!(event, multi_buffer::Event::Edited { .. }) {
                    sender.send(()).log_err();
                }
            });
            // Replacing the patch drops the render and closes the event channel.
            drop(buffer);
            loop {
                receiver.changed().await?;
                if let Some(diff) = hunk.read_with(cx, |buffer, _| buffer.diff_for(buffer_id))? {
                    break diff;
                }
            }
        };
        let old = diff.read_with(cx, |diff, cx| diff.base_text(cx).as_rope().clone());
        let new = current.read_with(cx, |buffer, _| buffer.as_rope().clone());
        edits.push(Edit::Hunk {
            row: *row,
            old,
            new,
            created,
        });
    }
    Ok(())
}

fn normalized_text(text: &str) -> Cow<'_, str> {
    let mut text = Cow::Borrowed(text);
    if text.contains('\r') {
        LineEnding::normalize(text.to_mut());
    }
    text
}

// A mismatch may mean the watcher hasn't delivered the write yet. Only a
// creation matching the entire file may yield AE1's destructive `None`.
fn reverse_edits(mut text: String, edits: Vec<Edit>) -> Option<Option<Rope>> {
    for (index, edit) in edits.into_iter().enumerate().rev() {
        let (start, old, new, created) = match edit {
            Edit::Legacy(ref diff) => {
                let mut new = normalized_text(&diff.new_text);
                if let Some(rest) = new.strip_prefix('\u{feff}')
                    && text.starts_with(rest)
                {
                    if text.contains(new.as_ref()) {
                        return None;
                    }
                    new.to_mut().remove(0);
                }
                let start = text.find(new.as_ref())?;
                // Include overlapping matches. A deletion without coordinates
                // can be placed only if it emptied the file.
                if let Some(first) = text.get(start..)?.chars().next()
                    && text.get(start + first.len_utf8()..)?.contains(new.as_ref())
                {
                    return None;
                }
                let mut old = normalized_text(diff.old_text.as_deref().unwrap_or_default());
                if start == 0 && old.starts_with('\u{feff}') {
                    old.to_mut().remove(0);
                }
                (start, old, new, diff.old_text.is_none())
            }
            Edit::Hunk {
                row,
                old,
                new,
                created,
            } => {
                let start = if row == 0 {
                    0
                } else {
                    text.match_indices('\n').nth(row as usize - 1)?.0 + 1
                };
                let new = new.to_string();
                let rest = text.get(start..)?.strip_prefix(&new)?;
                if !new.is_empty() && !new.ends_with('\n') && !rest.is_empty() {
                    return None;
                }
                (start, Cow::Owned(old.to_string()), Cow::Owned(new), created)
            }
        };
        if created {
            return (index == 0 && old.is_empty() && text == new).then_some(None);
        }
        if text.len() - new.len() + old.len() > MAX_BYTES {
            return None;
        }
        text.replace_range(start..start + new.len(), &old);
    }
    Some(Some(Rope::from(text)))
}
