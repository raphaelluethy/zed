use super::{ActionLog, ChangeAuthor, TrackedBuffer, TrackedBufferStatus};
use collections::VecDeque;
use futures::channel::oneshot;
use gpui::{App, AppContext, Context, Entity, Task};
use language::Buffer;
use std::sync::{Arc, Mutex};
use text::{BufferSnapshot, Rope};
use util::ResultExt as _;

const MAX_UPDATES: usize = 32;

fn push_recent<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() == MAX_UPDATES {
        queue.pop_front();
    }
    queue.push_back(item);
}

#[derive(Default)]
pub(super) struct DiskWrites {
    reloads: VecDeque<clock::Global>,
    pending: VecDeque<(clock::Global, Rope, oneshot::Sender<bool>)>,
    // Only the serial background rebases access the queue. Disabling recording
    // drops the handle without waiting for an in-flight rebase.
    history: Arc<Mutex<VecDeque<UserUpdate>>>,
}

struct UserUpdate {
    text_before: Rope,
    base_before: Rope,
    base_after: Rope,
}

impl ActionLog {
    /// Enable this before a file can reload. Disabling it forgets previous reloads.
    pub fn set_record_user_updates(&mut self, record: bool, cx: &mut Context<Self>) {
        if let Some(linked) = &self.linked_action_log {
            linked.update(cx, |log, cx| log.set_record_user_updates(record, cx));
        }
        if self.record_user_updates && !record {
            for tracked in self.tracked_buffers.values_mut() {
                tracked.disk_writes = None;
            }
        }
        self.record_user_updates = record;
    }

    pub(super) fn record_reload(&mut self, buffer: &Entity<Buffer>, cx: &App) {
        if !self.record_user_updates {
            return;
        }
        if let Some(tracked) = self.tracked_buffers.get_mut(buffer) {
            // A save can make typing look clean by the time its rebase runs.
            let writes = tracked.disk_writes.get_or_insert_default();
            push_recent(&mut writes.reloads, buffer.read(cx).saved_version().clone());
        }
    }

    /// Attribute an agent's disk write after the buffer has reloaded it.
    /// Pass `None` only when the agent proved it created the file: Reject can
    /// delete it. Pass `Some` even for an empty file or uncertain prior existence.
    /// Returns whether this log accepted the attribution, not whether its diff
    /// has finished updating. Dropping the task does not cancel the attribution.
    pub fn agent_wrote_file(
        &mut self,
        buffer: Entity<Buffer>,
        before_text: Option<Rope>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if !self.record_user_updates {
            return Task::ready(false);
        }
        let current = buffer.read(cx);
        if current.saved_version() != &current.version || current.is_dirty() {
            return Task::ready(false);
        }
        if let Some(linked) = &self.linked_action_log {
            linked.update(cx, |log, cx| {
                drop(log.agent_wrote_file(buffer.clone(), before_text.clone(), cx));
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
            tracked.schedule_diff_update(ChangeAuthor::Agent, cx);
            return Task::ready(true);
        };
        let Some(tracked) = self.tracked_buffers.get_mut(&buffer) else {
            let tracked = self.track_buffer_internal(buffer, false, cx);
            tracked.diff_base = before_text;
            tracked.schedule_diff_update(ChangeAuthor::Agent, cx);
            return Task::ready(true);
        };

        // Re-registering would reset the version used to protect user edits
        // when rejecting a newly created file.
        let Some(writes) = &mut tracked.disk_writes else {
            return Task::ready(false);
        };
        let version = buffer.read(cx).version();
        if !writes.reloads.contains(&version) {
            return Task::ready(false);
        }
        let (sender, receiver) = oneshot::channel();
        push_recent(&mut writes.pending, (version, before_text, sender));
        tracked.schedule_diff_update(ChangeAuthor::AgentOnDisk, cx);
        cx.background_spawn(async move { receiver.await.unwrap_or(false) })
    }
}

impl TrackedBuffer {
    pub(super) fn spawn_rebase(
        &mut self,
        author: ChangeAuthor,
        snapshot: &BufferSnapshot,
        rebase: impl Future<Output = (Arc<str>, Rope)> + Send + 'static,
        cx: &App,
    ) -> Task<(Arc<str>, Rope)> {
        let Some(writes) = &mut self.disk_writes else {
            return cx.background_spawn(rebase);
        };
        match author {
            ChangeAuthor::User
                if self.snapshot.version != snapshot.version
                    && writes.reloads.contains(&snapshot.version) =>
            {
                let history = writes.history.clone();
                let text_before = self.snapshot.as_rope().clone();
                let base_before = self.diff_base.clone();
                cx.background_spawn(async move {
                    let result = rebase.await;
                    if let Some(mut history) = history.lock().log_err() {
                        push_recent(
                            &mut history,
                            UserUpdate {
                                text_before,
                                base_before,
                                base_after: result.1.clone(),
                            },
                        );
                    }
                    result
                })
            }
            // Keep schedules a user rebase without changing the text version.
            ChangeAuthor::Agent | ChangeAuthor::User => {
                writes
                    .reloads
                    .retain(|version| version.changed_since(&snapshot.version));
                if writes.reloads.is_empty() && writes.pending.is_empty() {
                    self.disk_writes = None;
                } else {
                    writes.history = Arc::default();
                }
                cx.background_spawn(rebase)
            }
            ChangeAuthor::AgentOnDisk => {
                let Some((_, before, sender)) = writes
                    .pending
                    .pop_front_if(|(version, ..)| *version == snapshot.version)
                else {
                    return cx.background_spawn(rebase);
                };
                if self.snapshot.version != snapshot.version {
                    return cx.background_spawn(rebase);
                }
                let history = writes.history.clone();
                let base = self.diff_base.clone();
                cx.background_spawn(async move {
                    if let Some(mut history) = history.lock().log_err()
                        && let Some(original) = base_before_reload(&history, &before, &base)
                    {
                        history.clear();
                        sender.send(true).ok();
                        return (Arc::from(original.to_string()), original);
                    }
                    sender.send(false).ok();
                    rebase.await
                })
            }
        }
    }
}

fn base_before_reload(history: &VecDeque<UserUpdate>, before: &Rope, base: &Rope) -> Option<Rope> {
    let mut expected = base;
    for update in history.iter().rev() {
        // Keep and Git commits can advance the base without editing the buffer.
        if !same_text(expected, &update.base_after) {
            break;
        }
        if same_text(before, &update.text_before) {
            return Some(update.base_before.clone());
        }
        expected = &update.base_before;
    }
    None
}

fn same_text(left: &Rope, right: &Rope) -> bool {
    left.len() == right.len() && left.chars().eq(right.chars())
}

#[cfg(test)]
mod tests {
    use super::super::{ActionLog, DiffStats};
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
                log.agent_wrote_file(buffer.clone(), before.map(Rope::from), cx)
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
            log.agent_wrote_file(buffer.clone(), Some(original.into()), cx)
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
        let (fs, buffer, parent) = setup("first\nmid\nend", cx).await;
        let project = parent.read_with(cx, |log, _| log.project().clone());
        let log = cx.new(|_| ActionLog::new(project).with_linked_action_log(parent.clone()));
        log.update(cx, |log, cx| log.set_record_user_updates(true, cx));
        assert!(report(&log, &buffer, Some("start\nmid\nend"), cx).await);
        reload(&fs, "first\nmid\nlast", cx).await;
        let (unmatched, matched) = log.update(cx, |log, cx| {
            (
                log.agent_wrote_file(buffer.clone(), Some("other".into()), cx),
                log.agent_wrote_file(buffer.clone(), Some("first\nmid\nend".into()), cx),
            )
        });
        assert!(!unmatched.await);
        assert!(matched.await);
        cx.run_until_parked();
        for action_log in [&log, &parent] {
            action_log.read_with(cx, |log, cx| {
                let (buffer, diff) = log.changed_buffers(cx).next().expect("reviewable file");
                let diff = diff.read(cx).snapshot(cx);
                assert_eq!(diff.hunks(buffer.read(cx)).count(), 2);
                assert_eq!(diff.base_text().text(), "start\nmid\nend");
            });
        }
        parent
            .update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            "start\nmid\nend"
        );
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
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        assert!(
            fs.load(path!("/dir/file").as_ref())
                .await
                .expect("preserved file")
                .contains("mine\n")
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
    async fn test_do_not_claim_unsaved_typing(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("before", cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(true, cx);
            log.buffer_read(buffer.clone(), cx);
        });
        reload(&fs, "after", cx).await;
        buffer.update(cx, |buffer, cx| buffer.append("mine", cx));
        assert!(!report(&log, &buffer, Some("before"), cx).await);
        assert_no_changes(&log, cx);
    }

    #[gpui::test]
    async fn test_late_report_cannot_claim_saved_typing(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("before\n", cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(true, cx);
            log.buffer_read(buffer.clone(), cx);
        });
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
        let (_, buffer, log) = setup("before\n", cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(true, cx);
            log.buffer_read(buffer.clone(), cx);
        });
        // Both Edited events see the final version when GPUI flushes this update.
        buffer.update(cx, |buffer, cx| {
            buffer.append("mine\n", cx);
            buffer.did_save(buffer.version(), None, cx);
            buffer.edit([(0..6, "after")], None, cx);
            buffer.did_reload(buffer.version(), buffer.line_ending(), None, cx);
        });
        assert!(!report(&log, &buffer, Some("before\n"), cx).await);
        assert_no_changes(&log, cx);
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

    #[gpui::test]
    async fn test_only_last_32_updates_can_be_claimed(cx: &mut TestAppContext) {
        let (fs, buffer, log) = setup("0", cx).await;
        log.update(cx, |log, cx| {
            log.set_record_user_updates(true, cx);
            log.buffer_read(buffer.clone(), cx);
        });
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
