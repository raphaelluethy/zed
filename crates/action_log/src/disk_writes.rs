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
