use super::{ActionLog, ChangeAuthor, TrackedBuffer, TrackedBufferStatus};
use collections::VecDeque;
use futures::channel::oneshot;
use gpui::{App, AppContext, AsyncApp, Context, Entity, Task, WeakEntity};
use language::{Buffer, BufferEvent};
use std::sync::Arc;
use text::{BufferSnapshot, Edit, Patch, Rope};

const MAX_UPDATES: usize = 32;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;

fn push_recent<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() == MAX_UPDATES {
        queue.pop_front();
    }
    queue.push_back(item);
}

#[derive(Default)]
pub(super) struct DiskWrites {
    clean_edit: Option<clock::Global>,
    reloads: VecDeque<clock::Global>,
    pending: VecDeque<PendingWrite>,
    history: Arc<VecDeque<UserUpdate>>,
}

struct PendingWrite {
    version: clock::Global,
    before: Rope,
    initial: bool,
    sender: Option<oneshot::Sender<bool>>,
}

#[derive(Clone)]
struct UserUpdate {
    version_before: clock::Global,
    text_before: Rope,
    base_before: Rope,
    base_after: Rope,
}

impl UserUpdate {
    fn bytes(&self) -> usize {
        self.text_before.len() + self.base_before.len() + self.base_after.len()
    }
}

impl ActionLog {
    /// Enable each log independently before a file can reload. Disabling it forgets previous reloads.
    pub fn set_record_user_updates(&mut self, record: bool, _cx: &mut Context<Self>) {
        if self.record_user_updates && !record {
            for tracked in self.tracked_buffers.values_mut() {
                tracked.disk_writes = None;
            }
        }
        self.record_user_updates = record;
    }

    /// Observe an open buffer before a possible disk write, without claiming a read
    /// or moving the version that protects the user's edits on Reject.
    pub fn agent_will_write_file(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        if !self.record_user_updates {
            return;
        }
        if let Some(linked) = &self.linked_action_log {
            linked.update(cx, |log, cx| log.agent_will_write_file(buffer.clone(), cx));
        }
        if !self.tracked_buffers.contains_key(&buffer) {
            self.track_buffer_internal(buffer, false, cx);
        }
    }

    /// Native ACP writes already went through `buffer_edited` and have no reload.
    pub fn can_attribute_disk_write(
        &self,
        buffer: &Entity<Buffer>,
        version: &clock::Global,
    ) -> bool {
        self.tracked_buffers.get(buffer).is_none_or(|tracked| {
            tracked.disk_writes.as_ref().is_some_and(|writes| {
                writes.reloads.contains(version) || !writes.history.is_empty()
            })
        })
    }

    pub(super) fn record_reload(&mut self, buffer: &Entity<Buffer>, event: &BufferEvent, cx: &App) {
        let Some(tracked) = self.tracked_buffers.get_mut(buffer) else {
            return;
        };
        let current = buffer.read(cx);
        // Reloaded fires even for a touch. Only an actual reload pairs a clean
        // Edited with Reloaded without a Saved event in between.
        match event {
            BufferEvent::Edited { .. }
                if current.saved_version() == &current.version
                    && !current.is_dirty()
                    && current.version.changed_since(&tracked.version) =>
            {
                tracked.disk_writes.get_or_insert_default().clean_edit = Some(current.version());
            }
            BufferEvent::Edited { .. } | BufferEvent::Saved | BufferEvent::Reloaded => {
                if let Some(writes) = &mut tracked.disk_writes {
                    if let Some(version) = writes.clean_edit.take()
                        && matches!(event, BufferEvent::Reloaded)
                        && version == current.version
                        && current.saved_version() == &version
                        && !current.is_dirty()
                    {
                        push_recent(&mut writes.reloads, version);
                    }
                    tracked.prune_disk_writes();
                }
            }
            _ => {}
        }
    }

    /// Attribute an agent's disk write after the buffer has reloaded it.
    /// Capture `expected_version` from the snapshot used to reconstruct `before_text`.
    /// The worker normalizes CRLF to LF to match the buffer's byte offsets.
    /// Pass `None` only when the agent proved it created the file: Reject can
    /// delete it. Pass `Some` even for an empty file or uncertain prior existence.
    /// The result covers this log alone. Linked logs validate independently.
    /// Dropping the task does not cancel the attribution.
    pub fn agent_wrote_file(
        &mut self,
        buffer: Entity<Buffer>,
        before_text: Option<Rope>,
        expected_version: clock::Global,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if !self.record_user_updates {
            return Task::ready(false);
        }
        if before_text.is_none() {
            return Task::ready(self.queue_disk_write(buffer, None, expected_version, None, cx));
        }
        let (sender, receiver) = oneshot::channel();
        if !self.queue_disk_write(buffer, before_text, expected_version, Some(sender), cx) {
            return Task::ready(false);
        }
        cx.background_spawn(async move { receiver.await.unwrap_or(false) })
    }

    /// Creation is synchronous, so the return value is final. For `Some(before_text)`,
    /// `true` means queued. Only the originating log needs the worker's answer.
    fn queue_disk_write(
        &mut self,
        buffer: Entity<Buffer>,
        before_text: Option<Rope>,
        expected_version: clock::Global,
        sender: Option<oneshot::Sender<bool>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let current = buffer.read(cx);
        if current.version != expected_version
            || current.saved_version() != &expected_version
            || current.is_dirty()
        {
            return false;
        }
        let tracked = self.tracked_buffers.get(&buffer);
        let initial = tracked.is_none();
        if !initial && before_text.is_none() {
            return false;
        }
        if let Some(before) = &before_text {
            let mut remaining = MAX_PENDING_BYTES;
            if let Some(writes) = tracked.and_then(|tracked| tracked.disk_writes.as_ref()) {
                if writes.pending.len() == MAX_UPDATES {
                    return false;
                }
                remaining -= writes
                    .pending
                    .iter()
                    .map(|write| write.before.len())
                    .sum::<usize>();
            }
            if before.len() > remaining {
                return false;
            }
        }
        if let Some(linked) = &self.linked_action_log
            && linked.read(cx).record_user_updates
        {
            linked.update(cx, |log, cx| {
                log.queue_disk_write(
                    buffer.clone(),
                    before_text.clone(),
                    expected_version.clone(),
                    None,
                    cx,
                );
            });
        }

        let Some(before_text) = before_text else {
            // The file now exists on disk, so native creation would treat it as
            // an overwrite and restore the agent's own text on Reject.
            let tracked = self.track_buffer_internal(buffer, true, cx);
            tracked.status = TrackedBufferStatus::Created {
                existing_file_content: None,
            };
            tracked.diff_base = Rope::default();
            tracked.unreviewed_edits = Patch::new(vec![Edit {
                old: 0..1,
                new: 0..tracked.snapshot.max_point().row + 1,
            }]);
            tracked.schedule_diff_update(ChangeAuthor::Agent, cx);
            return true;
        };

        if !self.can_attribute_disk_write(&buffer, &expected_version) {
            return false;
        }
        // Re-registering would reset the version used to protect user edits
        // when rejecting a newly created file.
        let tracked = match self.tracked_buffers.get_mut(&buffer) {
            Some(tracked) => tracked,
            None => self.track_buffer_internal(buffer, false, cx),
        };
        let writes = tracked.disk_writes.get_or_insert_default();
        writes.pending.push_back(PendingWrite {
            version: expected_version,
            before: before_text,
            initial,
            sender,
        });
        tracked.schedule_diff_update(ChangeAuthor::AgentOnDisk, cx);
        true
    }

    pub(super) async fn apply_disk_write(
        this: &WeakEntity<ActionLog>,
        buffer: &Entity<Buffer>,
        snapshot: BufferSnapshot,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<()> {
        let Some((before, initial, history, base)) = this.update(cx, |log, _| {
            let tracked = log.tracked_buffers.get_mut(buffer)?;
            let writes = tracked.disk_writes.as_mut()?;
            let write = writes.pending.front()?;
            if write.version != snapshot.version {
                return None;
            }
            if tracked.snapshot.version != snapshot.version
                || (!write.initial && writes.history.is_empty())
            {
                writes.pending.pop_front();
                tracked.prune_disk_writes();
                return None;
            }
            Some((
                write.before.clone(),
                write.initial,
                writes.history.clone(),
                tracked.diff_base.clone(),
            ))
        })?
        else {
            return Ok(());
        };
        let matched = cx
            .background_spawn({
                let history = history.clone();
                async move {
                    let normalized = normalize_line_endings(&before);
                    if initial {
                        let (text, original) = match normalized {
                            Some(text) => {
                                let original = Rope::from(text.as_str());
                                (text, original)
                            }
                            None => (before.to_string(), before),
                        };
                        return Some((0, Arc::from(text), original));
                    }
                    let (index, original) =
                        base_before_reload(&history, &base, |old| match &normalized {
                            Some(text) => old.chunks().equals_str(text),
                            None => same_text(&before, old),
                        })?;
                    Some((index, Arc::from(original.to_string()), original))
                }
            })
            .await;
        let accepted = this.update(cx, |log, _| {
            let tracked = log.tracked_buffers.get_mut(buffer)?;
            let writes = tracked.disk_writes.as_mut()?;
            // Disabling recording while the worker ran discarded its history.
            if !Arc::ptr_eq(&history, &writes.history) {
                return None;
            }
            let write = writes.pending.pop_front()?;
            let (index, text, original) = matched?;
            if let Some(update) = history.get(index)
                && update.version_before == tracked.version
            {
                tracked.version = snapshot.version.clone();
            }
            drop(history);
            Arc::make_mut(&mut writes.history).truncate(index);
            tracked.prune_disk_writes();
            Some((text, original, write.sender))
        })?;
        if let Some((text, original, sender)) = accepted {
            Self::update_diff(
                this,
                buffer,
                ChangeAuthor::AgentOnDisk,
                snapshot,
                text,
                original,
                cx,
            )
            .await?;
            if let Some(sender) = sender {
                sender.send(true).ok();
            }
        }
        Ok(())
    }
}

impl TrackedBuffer {
    pub(super) fn record_rebase(
        &mut self,
        author: ChangeAuthor,
        snapshot: &BufferSnapshot,
        new_base: &Rope,
    ) {
        let Some(writes) = &mut self.disk_writes else {
            return;
        };
        if matches!(author, ChangeAuthor::AgentOnDisk) {
            return;
        }
        // Keep schedules a user rebase without changing the text version.
        if matches!(author, ChangeAuthor::User)
            && self.snapshot.version != snapshot.version
            && writes.reloads.contains(&snapshot.version)
        {
            let history = Arc::make_mut(&mut writes.history);
            let update = UserUpdate {
                version_before: self.snapshot.version.clone(),
                text_before: self.snapshot.as_rope().clone(),
                base_before: self.diff_base.clone(),
                base_after: new_base.clone(),
            };
            if update.bytes() > MAX_HISTORY_BYTES {
                // A gap would let an older report claim an unrecorded reload.
                history.clear();
            } else {
                push_recent(history, update);
                let mut bytes = history.iter().map(UserUpdate::bytes).sum::<usize>();
                while bytes > MAX_HISTORY_BYTES
                    && let Some(oldest) = history.pop_front()
                {
                    bytes -= oldest.bytes();
                }
            }
        } else {
            Arc::make_mut(&mut writes.history).clear();
        }
        writes
            .reloads
            .retain(|version| version.changed_since(&snapshot.version));
        self.prune_disk_writes();
    }

    fn prune_disk_writes(&mut self) {
        if let Some(writes) = &self.disk_writes
            && writes.clean_edit.is_none()
            && writes.reloads.is_empty()
            && writes.pending.is_empty()
            && writes.history.is_empty()
        {
            self.disk_writes = None;
        }
    }
}

fn normalize_line_endings(before: &Rope) -> Option<String> {
    if !before.chunks().any(|chunk| chunk.contains('\r')) {
        return None;
    }
    let mut text = String::with_capacity(before.len());
    let mut previous_ended_with_cr = false;
    for chunk in before.chunks() {
        let mut rest = if previous_ended_with_cr {
            chunk.strip_prefix('\n').unwrap_or(chunk)
        } else {
            chunk
        };
        while let Some((prefix, suffix)) = rest.split_once('\r') {
            text.push_str(prefix);
            text.push('\n');
            rest = suffix.strip_prefix('\n').unwrap_or(suffix);
        }
        text.push_str(rest);
        previous_ended_with_cr = chunk.ends_with('\r');
    }
    Some(text)
}

fn base_before_reload(
    history: &VecDeque<UserUpdate>,
    base: &Rope,
    matches_before: impl Fn(&Rope) -> bool,
) -> Option<(usize, Rope)> {
    let mut expected = base;
    for (index, update) in history.iter().enumerate().rev() {
        // Keep and Git commits can advance the base without editing the buffer.
        if !same_text(expected, &update.base_after) {
            break;
        }
        if matches_before(&update.text_before) {
            return Some((index, update.base_before.clone()));
        }
        expected = &update.base_before;
    }
    None
}

fn same_text(left: &Rope, right: &Rope) -> bool {
    if left.summary() != right.summary() {
        return false;
    }
    // The same text can have different chunk boundaries after editing.
    let mut right_chunks = right.bytes_in_range(0..right.len());
    let mut remaining: &[u8] = &[];
    for mut chunk in left.bytes_in_range(0..left.len()) {
        while !chunk.is_empty() {
            if remaining.is_empty() {
                let Some(next) = right_chunks.next() else {
                    return false;
                };
                remaining = next;
            }
            let length = chunk.len().min(remaining.len());
            let (left, left_rest) = chunk.split_at(length);
            let (right, right_rest) = remaining.split_at(length);
            if !std::ptr::eq(left, right) && left != right {
                return false;
            }
            chunk = left_rest;
            remaining = right_rest;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::{ActionLog, DiffStats};
    use futures::FutureExt as _;
    use gpui::{AppContext, Entity, TestAppContext};
    use language::{Buffer, BufferEvent};
    use project::{FakeFs, Fs, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use std::sync::Arc;
    use text::Rope;
    use util::path;

    async fn setup(
        text: &str,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Buffer>, Entity<ActionLog>) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), json!({"file": text})).await;
        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let path = project
            .read_with(cx, |project, cx| project.find_project_path("dir/file", cx))
            .expect("test file in project");
        let buffer = project
            .update(cx, |project, cx| project.open_buffer(path, cx))
            .await
            .expect("open test file");
        let log = cx.new(|_| ActionLog::new(project));
        (fs, buffer, log)
    }

    async fn tracked_file(
        text: &str,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Buffer>, Entity<ActionLog>) {
        let (fs, buffer, log) = setup(text, cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(true, cx);
            log.buffer_read(buffer.clone(), cx);
        });
        (fs, buffer, log)
    }

    async fn reload(fs: &FakeFs, text: &str, cx: &mut TestAppContext) {
        fs.insert_file(path!("/dir/file"), text.as_bytes().to_vec())
            .await;
        cx.run_until_parked();
    }

    async fn report(
        log: &Entity<ActionLog>,
        buffer: &Entity<Buffer>,
        before: Option<&str>,
        cx: &mut TestAppContext,
    ) -> bool {
        let accepted = log
            .update(cx, |log, cx| {
                log.agent_wrote_file(
                    buffer.clone(),
                    before.map(Rope::from),
                    buffer.read(cx).version(),
                    cx,
                )
            })
            .await;
        cx.run_until_parked();
        accepted
    }

    fn assert_no_changes(log: &Entity<ActionLog>, cx: &TestAppContext) {
        log.read_with(cx, |log, cx| {
            assert!(log.changed_buffers(cx).next().is_none())
        });
    }

    #[gpui::test(iterations = 10)]
    async fn test_reattribute_reload(cx: &mut TestAppContext) {
        let original = "old\nseparator\nlast\n";
        let (fs, buffer, log) = setup(original, cx).await;
        log.update(cx, |log, cx| {
            log.buffer_read(buffer.clone(), cx);
            log.set_record_user_updates(true, cx);
        });
        let mut events = cx.events(&buffer);
        reload(&fs, "new\nseparator\nlast\n", cx).await;
        let mut edits = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, BufferEvent::Edited { .. } | BufferEvent::Reloaded));
        assert!(matches!(edits.next(), Some(BufferEvent::Edited { .. })));
        assert_eq!(edits.next(), Some(BufferEvent::Reloaded));
        assert_no_changes(&log, cx);
        drop(log.update(cx, |log, cx| {
            log.agent_wrote_file(
                buffer.clone(),
                Some(original.into()),
                buffer.read(cx).version(),
                cx,
            )
        }));
        cx.run_until_parked();
        assert_eq!(
            log.read_with(cx, ActionLog::diff_stats),
            DiffStats {
                lines_added: 1,
                lines_removed: 1
            }
        );

        buffer.update(cx, |buffer, cx| buffer.append("mine\n", cx));
        cx.run_until_parked();
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("saved file"),
            "old\nseparator\nlast\nmine\n"
        );
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_keep_then_reject_next_write(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("first\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, Some(""), cx).await);
        assert_eq!(log.read_with(cx, ActionLog::diff_stats).lines_added, 1);
        log.update(cx, |log, cx| log.keep_all_edits(None, cx));
        cx.run_until_parked();
        reload(&fs, "second\n", cx).await;
        assert!(report(&log, &buffer, Some("first\n"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("kept file"),
            "first\n"
        );
    }

    #[gpui::test(iterations = 10)]
    async fn test_queued_reports_preserve_unreviewed_edits(cx: &mut TestAppContext) {
        let original = "start\ngap\nmid\ngap\nend";
        let first_write = "first\ngap\nmid\ngap\nend";
        let (fs, buffer, root) = setup(first_write, cx).await;
        let project = root.read_with(cx, |log, _| log.project().clone());
        let parent =
            cx.new(|_| ActionLog::new(project.clone()).with_linked_action_log(root.clone()));
        let log = cx.new(|_| ActionLog::new(project).with_linked_action_log(parent.clone()));
        for action_log in [&log, &parent, &root] {
            action_log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        }
        assert!(report(&log, &buffer, Some(original), cx).await);
        // A full-file write overlaps the first unreviewed hunk and changes two other lines.
        reload(&fs, "revised\ngap\nmiddle\ngap\nlast", cx).await;
        let (unmatched, matched) = log.update(cx, |log, cx| {
            (
                log.agent_wrote_file(
                    buffer.clone(),
                    Some("other".into()),
                    buffer.read(cx).version(),
                    cx,
                ),
                log.agent_wrote_file(
                    buffer.clone(),
                    Some(first_write.into()),
                    buffer.read(cx).version(),
                    cx,
                ),
            )
        });
        assert!(!unmatched.await);
        assert!(matched.await);
        cx.run_until_parked();
        for action_log in [&log, &parent, &root] {
            action_log.read_with(cx, |log, cx| {
                let (buffer, diff) = log.changed_buffers(cx).next().expect("reviewable file");
                let diff = diff.read(cx).snapshot(cx);
                assert_eq!(diff.hunks(buffer.read(cx)).count(), 3);
                assert_eq!(diff.base_text().text(), original);
            });
        }
        parent
            .update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), original);
    }

    #[gpui::test]
    async fn test_reject_created_file(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("created\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, None, cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert!(!fs.is_file(path!("/dir/file").as_ref()).await);
    }

    #[gpui::test]
    async fn test_reject_created_file_after_second_write(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("created\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, None, cx).await);
        reload(&fs, "revised\n", cx).await;
        assert!(report(&log, &buffer, Some("created\n"), cx).await);
        assert!(log.read_with(cx, |log, cx| log.stale_buffers(cx).next().is_none()));
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert!(!fs.is_file(path!("/dir/file").as_ref()).await);
    }

    #[gpui::test]
    async fn test_creation_report_cannot_replace_tracked_file(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("existing\n", cx).await;
        reload(&fs, "written\n", cx).await;
        assert!(report(&log, &buffer, Some("existing\n"), cx).await);
        assert!(!report(&log, &buffer, None, cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("existing file"),
            "existing\n"
        );
    }

    #[gpui::test]
    async fn test_duplicate_creation_cannot_erase_saved_typing(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("created\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, None, cx).await);
        buffer.update(cx, |buffer, cx| buffer.append("mine\n", cx));
        let project = log.read_with(cx, |log, _| log.project().clone());
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .expect("save typing");
        assert!(!report(&log, &buffer, None, cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("saved file"),
            "created\nmine\n"
        );
    }

    #[gpui::test]
    async fn test_new_file_with_saved_user_edits_is_not_deleted(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("created\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, None, cx).await);
        buffer.update(cx, |buffer, cx| buffer.append("mine\n", cx));
        let project = log.read_with(cx, |log, _| log.project().clone());
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .expect("save typing");
        reload(&fs, "revised\nmine\n", cx).await;
        assert!(report(&log, &buffer, Some("created\nmine\n"), cx).await);
        assert!(log.read_with(cx, |log, cx| log.stale_buffers(cx).next().is_some()));
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("preserved file"),
            "revised\nmine\n"
        );
    }

    #[gpui::test]
    async fn test_reject_keeps_existing_empty_file(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("written\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, Some(""), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("existing file"),
            ""
        );
    }

    #[gpui::test]
    async fn test_untracked_report_must_match_reconstruction_version(cx: &mut TestAppContext) {
        let (_, buffer, log) = setup("after\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        let version = buffer.read_with(cx, |buffer, _| buffer.version());
        buffer.update(cx, |buffer, cx| {
            buffer.append("mine\n", cx);
            buffer.did_save(buffer.version(), None, cx);
        });
        let accepted = log
            .update(cx, |log, cx| {
                log.agent_wrote_file(buffer.clone(), Some("before\n".into()), version, cx)
            })
            .await;
        assert!(!accepted);
        cx.run_until_parked();
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_report_before_saved_edit_event_cannot_skip_the_user_rebase(
        cx: &mut TestAppContext,
    ) {
        let (fs, buffer, log) = tracked_file("before\n", cx).await;
        reload(&fs, "after\n", cx).await;
        // Queue the report before GPUI delivers Edited to the log.
        let accepted = cx.update(|cx| {
            buffer.update(cx, |buffer, cx| {
                buffer.append("mine\n", cx);
                buffer.did_save(buffer.version(), None, cx);
            });
            log.update(cx, |log, cx| {
                log.agent_wrote_file(
                    buffer.clone(),
                    Some("before\n".into()),
                    buffer.read(cx).version(),
                    cx,
                )
            })
        });
        assert!(!accepted.await);
        cx.run_until_parked();
        assert_no_changes(&log, cx);
        assert!(!report(&log, &buffer, Some("before\n"), cx).await);
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            "after\nmine\n"
        );
    }

    #[gpui::test]
    async fn test_do_not_claim_unsaved_typing(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("before", cx).await;
        reload(&fs, "after", cx).await;
        buffer.update(cx, |buffer, cx| buffer.append("mine", cx));
        assert!(!report(&log, &buffer, Some("before"), cx).await);
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_late_report_cannot_claim_saved_typing(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("before\n", cx).await;
        let project = log.read_with(cx, |log, _| log.project().clone());
        buffer.update(cx, |buffer, cx| buffer.append("mine\n", cx));
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .expect("save typing");
        reload(&fs, "after\nmine\n", cx).await;
        assert!(!report(&log, &buffer, Some("before\n"), cx).await);
        assert!(report(&log, &buffer, Some("before\nmine\n"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            "before\nmine\n"
        );
    }

    #[gpui::test]
    async fn test_coalesced_save_and_reload(cx: &mut TestAppContext) {
        let (_, buffer, log) = tracked_file("before\n", cx).await;
        buffer.update(cx, |buffer, cx| {
            buffer.append("mine\n", cx);
            buffer.did_save(buffer.version(), None, cx);
            buffer.did_reload(buffer.version(), buffer.line_ending(), None, cx);
        });
        assert!(!report(&log, &buffer, Some("before\n"), cx).await);
        assert_no_changes(&log, cx);

        // Both Edited events see the final version when GPUI flushes this update.
        buffer.update(cx, |buffer, cx| {
            buffer.append("more\n", cx);
            buffer.did_save(buffer.version(), None, cx);
            buffer.edit([(0..6, "after")], None, cx);
            buffer.did_reload(buffer.version(), buffer.line_ending(), None, cx);
        });
        assert!(!report(&log, &buffer, Some("before\nmine\n"), cx).await);
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_crlf_reload(cx: &mut TestAppContext) {
        // Split the first CRLF across two rope chunks.
        let first_line = "x".repeat(127);
        let original = format!("{first_line}\r\nsecond\r\nlast\r\n");
        let (fs, buffer, log) = tracked_file(&original, cx).await;
        reload(&fs, &format!("{first_line}\r\nchanged\r\nlast\r\n"), cx).await;
        assert!(report(&log, &buffer, Some(&original), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("CRLF file"),
            original
        );
    }

    #[gpui::test]
    async fn test_match_across_different_chunk_boundaries(cx: &mut TestAppContext) {
        let original = "é".repeat(200);
        let (fs, buffer, log) = tracked_file(&original, cx).await;
        reload(&fs, "changed", cx).await;
        let mut before = Rope::from("é".repeat(48));
        before.push(&"é".repeat(152));
        let mut wrong = before.clone();
        wrong.replace(256..258, "è");
        assert_eq!(before.summary(), wrong.summary());
        for (text, expected) in [(wrong, false), (before, true)] {
            let accepted = log
                .update(cx, |log, cx| {
                    log.agent_wrote_file(buffer.clone(), Some(text), buffer.read(cx).version(), cx)
                })
                .await;
            assert_eq!(accepted, expected);
        }
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), original);
    }

    #[gpui::test]
    async fn test_untracked_crlf_partial_keep(cx: &mut TestAppContext) {
        let (_, buffer, log) = setup("one\r\nmiddle\r\nthree\r\n", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, Some("1\r\nmiddle\r3\r\n"), cx).await);
        log.update(cx, |log, cx| {
            log.keep_edits_in_range(buffer.clone(), 0..1, None, cx)
        });
        cx.run_until_parked();
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            "one\nmiddle\n3\n"
        );
    }

    #[gpui::test]
    async fn test_reverse_order_reports(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("initial", cx).await;
        reload(&fs, "first", cx).await;
        reload(&fs, "second", cx).await;
        assert!(report(&log, &buffer, Some("first"), cx).await);
        assert!(!report(&log, &buffer, Some("first"), cx).await);
        assert!(report(&log, &buffer, Some("initial"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "initial");
    }

    #[gpui::test]
    async fn test_keep_prevents_late_attribution(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("initial", cx).await;
        reload(&fs, "first", cx).await;
        reload(&fs, "second", cx).await;
        assert!(report(&log, &buffer, Some("first"), cx).await);
        log.update(cx, |log, cx| log.keep_all_edits(None, cx));
        assert!(!report(&log, &buffer, Some("initial"), cx).await);
        assert_no_changes(&log, cx);
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "second");
    }

    #[gpui::test]
    async fn test_partial_keep_prevents_late_attribution(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("initial", cx).await;
        reload(&fs, "1\nmiddle\n3", cx).await;
        reload(&fs, "one\nmiddle\nthree", cx).await;
        assert!(report(&log, &buffer, Some("1\nmiddle\n3"), cx).await);
        log.update(cx, |log, cx| {
            log.keep_edits_in_range(buffer.clone(), 0..1, None, cx)
        });
        assert!(!report(&log, &buffer, Some("initial"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            "one\nmiddle\n3"
        );
    }

    #[gpui::test]
    async fn test_undo_reject_prevents_late_attribution(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("initial", cx).await;
        reload(&fs, "first", cx).await;
        reload(&fs, "second", cx).await;
        assert!(report(&log, &buffer, Some("first"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "first");
        log.update(cx, |log, cx| log.undo_last_reject(cx)).await;
        cx.run_until_parked();
        let after_undo = log.read_with(cx, |log, cx| log.changed_buffers(cx).count());
        assert!(!report(&log, &buffer, Some("initial"), cx).await);
        assert_eq!(
            log.read_with(cx, |log, cx| log.changed_buffers(cx).count()),
            after_undo
        );
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "second");
    }

    #[gpui::test]
    async fn test_linked_logs_record_independently(cx: &mut TestAppContext) {
        let (fs, buffer, parent) = tracked_file("before", cx).await;
        let project = parent.read_with(cx, |log, _| log.project().clone());
        let child =
            cx.new(|_| ActionLog::new(project.clone()).with_linked_action_log(parent.clone()));
        let sibling = cx.new(|_| ActionLog::new(project).with_linked_action_log(parent.clone()));
        child.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        sibling.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        reload(&fs, "after", cx).await;
        child.update(cx, |log, cx| log.set_record_user_updates(false, cx));
        assert!(report(&sibling, &buffer, Some("before"), cx).await);
        assert_no_changes(&child, cx);
        parent
            .update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "before");
    }

    #[gpui::test]
    async fn test_child_cannot_enable_parent_recording(cx: &mut TestAppContext) {
        let (_, buffer, parent) = setup("after", cx).await;
        let project = parent.read_with(cx, |log, _| log.project().clone());
        let child = cx.new(|_| ActionLog::new(project).with_linked_action_log(parent.clone()));
        child.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&child, &buffer, Some("before"), cx).await);
        assert_no_changes(&parent, cx);
        assert_eq!(
            child.read_with(cx, |log, cx| log.changed_buffers(cx).count()),
            1
        );
    }

    #[gpui::test]
    async fn test_recording_is_opt_in(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("before", cx).await;
        log.update(cx, |log, cx| log.buffer_read(buffer.clone(), cx));
        reload(&fs, "after", cx).await;
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "after");
        assert_no_changes(&log, cx);
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(!report(&log, &buffer, Some("before"), cx).await);
        assert_no_changes(&log, cx);
        reload(&fs, "another", cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(false, cx);
            log.set_record_user_updates(true, cx);
        });
        assert!(!report(&log, &buffer, Some("after"), cx).await);
        assert_no_changes(&log, cx);
    }

    fn sixteen_mib_rope() -> Rope {
        let mut rope = Rope::from("x");
        while rope.len() < 16 * 1024 * 1024 {
            rope.append(rope.clone());
        }
        rope
    }

    #[gpui::test]
    async fn test_oversized_write_is_refused_before_tracking(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("on disk", cx).await;
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        let mut before = sixteen_mib_rope();
        before.push("!");
        let result = log.update(cx, |log, cx| {
            log.agent_wrote_file(buffer.clone(), Some(before), buffer.read(cx).version(), cx)
        });
        assert_eq!(result.now_or_never(), Some(false));
        cx.run_until_parked();
        assert_no_changes(&log, cx);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        assert_eq!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("unmodified file"),
            "on disk"
        );
        assert!(report(&log, &buffer, Some("before"), cx).await);
    }

    #[gpui::test]
    async fn test_pending_byte_limit_preserves_queued_writes(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("a", cx).await;
        reload(&fs, "b", cx).await;
        reload(&fs, "c", cx).await;
        let filler = sixteen_mib_rope();
        let (queued, mut full, overflow) = log.update(cx, |log, cx| {
            let version = buffer.read(cx).version();
            (
                log.agent_wrote_file(buffer.clone(), Some("b".into()), version.clone(), cx),
                log.agent_wrote_file(
                    buffer.clone(),
                    Some(filler.slice(1..filler.len())),
                    version.clone(),
                    cx,
                ),
                log.agent_wrote_file(buffer.clone(), Some("a".into()), version, cx),
            )
        });
        assert_eq!((&mut full).now_or_never(), None);
        assert_eq!(overflow.now_or_never(), Some(false));
        assert!(queued.await);
        assert!(!full.await);
        assert!(report(&log, &buffer, Some("a"), cx).await);
    }

    #[gpui::test]
    async fn test_history_byte_limit_preserves_recent_reload(cx: &mut TestAppContext) {
        // Each reload retains three 3 MiB ropes. Two entries exceed 16 MiB.
        let tail = "x".repeat(3 * 1024 * 1024);
        let first = format!("first\n{tail}");
        let second = format!("second\n{tail}");
        let (fs, buffer, log) = tracked_file(&first, cx).await;
        reload(&fs, &second, cx).await;
        reload(&fs, &format!("third\n{tail}"), cx).await;
        assert!(!report(&log, &buffer, Some(&first), cx).await);
        assert_no_changes(&log, cx);
        assert!(report(&log, &buffer, Some(&second), cx).await);
        assert!(!report(&log, &buffer, Some(&first), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert!(buffer.read_with(cx, |buffer, _| {
            buffer.as_rope().chunks().equals_str(&second)
        }));
    }

    #[gpui::test]
    async fn test_oversized_history_entry_breaks_reload_chain(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("original", cx).await;
        let large = "x".repeat(6 * 1024 * 1024);
        reload(&fs, &large, cx).await;
        reload(&fs, &format!("header\n{large}"), cx).await;
        assert!(!report(&log, &buffer, Some(&large), cx).await);
        assert!(!report(&log, &buffer, Some("original"), cx).await);
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_only_last_32_updates_can_be_claimed(cx: &mut TestAppContext) {
        let (fs, buffer, log) = tracked_file("0", cx).await;
        for number in 1..=33 {
            reload(&fs, &number.to_string(), cx).await;
        }
        assert!(!report(&log, &buffer, Some("0"), cx).await);
        assert_no_changes(&log, cx);
        assert!(report(&log, &buffer, Some("1"), cx).await);
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "1");
    }
}
