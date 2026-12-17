use super::*;
use agent_settings::AgentSettings;
use fs::{FakeFs, Fs};
use gpui::{TestAppContext, UpdateGlobal};
use std::{path::Path, time::Duration};

struct Session {
    agent: ConnectionTo<Client>,
    thread: Entity<AcpThread>,
    log: Entity<ActionLog>,
    project: Entity<Project>,
    fs: Arc<FakeFs>,
    _agent_task: Task<anyhow::Result<()>>,
}

fn enable(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_user_settings(
                    &format!(r#"{{"agent":{{"review_external_agent_edits":{enabled}}}}}"#),
                    cx,
                )
                .expect("agent settings");
        });
        assert_eq!(
            AgentSettings::get_global(cx).review_external_agent_edits,
            enabled
        );
    });
}

fn edit(id: &'static str, path: &str, old: Option<&str>, new: &str) -> acp::SessionUpdate {
    acp::SessionUpdate::ToolCall(
        acp::ToolCall::new(id, "Write")
            .kind(acp::ToolKind::Edit)
            .status(acp::ToolCallStatus::Completed)
            .content(vec![
                acp::Diff::new(path, new)
                    .old_text(old.map(str::to_owned))
                    .into(),
            ]),
    )
}

impl Session {
    async fn new(enabled: bool, history: Vec<acp::SessionUpdate>, cx: &mut TestAppContext) -> Self {
        let (sender, receiver) = futures::channel::oneshot::channel();
        let (connection, project, _, _, updates, _, agent_task) =
            connect_fake_agent_with_handle(None, Some(sender), cx).await;
        let agent = receiver.await.expect("fake ACP agent");
        let fs = project.read_with(cx, |project, _| project.fs().as_fake());
        fs.insert_file("/a/file", b"before\n".to_vec()).await;
        *updates.lock().expect("history") = history;
        cx.update(|cx| assert!(!AgentSettings::get_global(cx).review_external_agent_edits));
        if enabled {
            enable(true, cx);
        }
        let thread = cx
            .update(|cx| {
                connection.load_session(
                    "session".into(),
                    project.clone(),
                    PathList::new(&[Path::new("/a")]),
                    None,
                    cx,
                )
            })
            .await
            .expect("session");
        let log = thread.read_with(cx, |thread, _| thread.action_log().clone());
        cx.run_until_parked();
        Self {
            agent,
            thread,
            log,
            project,
            fs,
            _agent_task: agent_task,
        }
    }

    fn send(&self, update: acp::SessionUpdate, cx: &mut TestAppContext) {
        self.agent
            .send_notification(acp::SessionNotification::new("session", update))
            .expect("agent update");
        cx.run_until_parked();
    }

    fn announce(&self, id: &'static str, path: &str, cx: &mut TestAppContext) {
        self.send(
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(id, "Write")
                    .kind(acp::ToolKind::Edit)
                    .status(acp::ToolCallStatus::InProgress)
                    .locations(vec![acp::ToolCallLocation::new(path)]),
            ),
            cx,
        );
    }

    fn assert_changes(&self, count: usize, cx: &TestAppContext) {
        assert_eq!(
            self.log
                .read_with(cx, |log, cx| log.changed_buffers(cx).count()),
            count
        );
    }

    async fn reject(&self, cx: &mut TestAppContext) {
        self.log
            .update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        cx.run_until_parked();
        self.assert_changes(0, cx);
    }

    async fn open(&self, cx: &mut TestAppContext) -> Entity<language::Buffer> {
        self.project
            .update(cx, |project, cx| {
                let path = project
                    .project_path_for_absolute_path(Path::new("/a/file"), cx)
                    .expect("project path");
                project.open_buffer(path, cx)
            })
            .await
            .expect("open buffer")
    }
}

#[gpui::test]
async fn opt_in_excludes_disabled_and_replayed_calls(cx: &mut TestAppContext) {
    let session = Session::new(false, vec![], cx).await;
    let initial = session.fs.metadata_call_count();
    session.send(edit("off", "/a/file", Some("wrong"), "before"), cx);
    assert_eq!(session.fs.metadata_call_count(), initial);
    assert!(
        session
            .project
            .read_with(cx, |project, cx| project.opened_buffers(cx).is_empty())
    );
    enable(true, cx);
    session.send(edit("off", "/a/file", Some("wrong"), "before"), cx);
    session.assert_changes(0, cx);
    session.send(
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new("live", "Write")
                .kind(acp::ToolKind::Execute)
                .status(acp::ToolCallStatus::InProgress)
                .content(vec![
                    acp::Diff::new("/a/file", "before")
                        .old_text("original".to_owned())
                        .into(),
                ]),
        ),
        cx,
    );
    session.assert_changes(0, cx);
    session.send(
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            "live",
            acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed),
        )),
        cx,
    );
    session.assert_changes(1, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("restored"),
        "original\n"
    );
}

#[gpui::test]
async fn releasing_the_thread_stops_recording(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    let buffer = session.open(cx).await;
    let log = session.log.clone();
    let thread = session.thread.downgrade();
    drop(session);
    cx.run_until_parked();
    assert!(thread.upgrade().is_none());
    let version = buffer.read_with(cx, |buffer, _| buffer.version());
    assert!(
        !log.update(cx, |log, cx| {
            log.agent_wrote_file(buffer, Some(text::Rope::from("earlier")), version, cx)
        })
        .await
    );
}

#[gpui::test]
async fn replay_remains_history_after_a_live_update(cx: &mut TestAppContext) {
    let history = edit("old", "/a/file", Some("historic"), "before");
    let session = Session::new(true, vec![history.clone()], cx).await;
    assert!(
        session
            .thread
            .read_with(cx, |thread, _| thread.tool_call(&"old".into()).is_some())
    );
    session.send(history, cx);
    session.assert_changes(0, cx);
}

#[gpui::test]
async fn rewind_discards_absence_proof_before_reusing_an_entry(cx: &mut TestAppContext) {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let (connection, project, _, _, _, _, agent_task) =
        connect_fake_agent_with_handle(None, Some(sender), cx).await;
    enable(true, cx);
    // The ACP transport can deliver notifications but has no truncate capability.
    let thread = cx
        .update(|cx| {
            Rc::new(acp_thread::StubAgentConnection::new().with_supports_load_session(true))
                .load_session(
                    "session".into(),
                    project.clone(),
                    PathList::default(),
                    None,
                    cx,
                )
        })
        .await
        .expect("rewindable thread");
    cx.update(|cx| connection.register_session(&thread, None, None, None, None, cx));
    let session = Session {
        agent: receiver.await.expect("fake ACP agent"),
        log: thread.read_with(cx, |thread, _| thread.action_log().clone()),
        thread,
        fs: project.read_with(cx, |project, _| project.fs().as_fake()),
        project,
        _agent_task: agent_task,
    };
    let client_id = acp_thread::ClientUserMessageId::new();
    session.thread.update(cx, |thread, cx| {
        thread.push_user_content_block(Some(client_id.clone()), "create".into(), cx);
    });
    session.announce("write", "/a/new", cx);
    session
        .thread
        .update(cx, |thread, cx| thread.rewind(client_id, cx))
        .await
        .expect("rewind");
    session.fs.insert_file("/a/new", b"user".to_vec()).await;
    session.thread.update(cx, |thread, cx| {
        assert!(thread.entries().is_empty());
        thread.push_user_content_block(None, "overwrite".into(), cx);
    });
    session.fs.insert_file("/a/new", b"written".to_vec()).await;
    // Even the same tool ID can refer to a new call after rewind.
    session.send(edit("write", "/a/new", None, "written"), cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/new"))
            .await
            .expect("existing file"),
        "written"
    );
}

#[gpui::test]
async fn refusal_allows_review_at_a_reused_entry(cx: &mut TestAppContext) {
    let session = Session::new(false, vec![], cx).await;
    session.thread.update(cx, |thread, cx| {
        thread.push_user_content_block(None, "first".into(), cx);
    });
    session.send(edit("disabled", "/a/file", None, "before\n"), cx);
    enable(true, cx);
    session.send(edit("handled", "/a/file", None, "before\n"), cx);
    session.thread.update(cx, |thread, cx| {
        thread.finish_local_turn(acp_v2::StopReason::Refusal, cx);
        assert!(thread.entries().is_empty());
        thread.push_user_content_block(None, "second".into(), cx);
    });
    session.fs.insert_file("/a/file", b"after\n".to_vec()).await;
    session.send(edit("one", "/a/file", Some("before"), "after"), cx);
    session.fs.insert_file("/a/other", b"new\n".to_vec()).await;
    session.send(
        edit(
            "two",
            "/a/other",
            Some("\u{feff}old\r\n"),
            "\u{feff}new\r\n",
        ),
        cx,
    );
    session.assert_changes(2, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("restored"),
        "before\n"
    );
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/other"))
            .await
            .expect("restored"),
        "old\n"
    );
}

#[gpui::test]
async fn refusal_discards_a_creation_waiting_for_reload(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.thread.update(cx, |thread, cx| {
        thread.push_user_content_block(None, "create".into(), cx);
    });
    session.announce("create", "/a/new", cx);
    session.fs.insert_file("/a/new", Vec::new()).await;
    let buffer = session
        .project
        .update(cx, |project, cx| project.open_local_buffer("/a/new", cx))
        .await
        .expect("open before the write finishes");
    cx.run_until_parked();
    session.fs.pause_events();
    session.fs.insert_file("/a/new", b"created".to_vec()).await;
    session.send(edit("create", "/a/new", None, "created"), cx);
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_empty()));
    session.assert_changes(0, cx);

    session.thread.update(cx, |thread, cx| {
        thread.finish_local_turn(acp_v2::StopReason::Refusal, cx);
        assert!(thread.entries().is_empty());
        thread.push_user_content_block(None, "modify".into(), cx);
    });
    session.fs.insert_file("/a/new", b"modified".to_vec()).await;
    session.send(edit("modify", "/a/new", Some("created"), "modified"), cx);
    session.fs.unpause_events_and_flush();
    cx.run_until_parked();
    session.assert_changes(1, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/new"))
            .await
            .expect("existing file"),
        "created"
    );
}

#[gpui::test]
async fn refusal_preserves_an_earlier_creation_announcement(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.announce("earlier", "/a/new", cx);
    session.thread.update(cx, |thread, cx| {
        thread.push_user_content_block(None, "later".into(), cx);
        thread.finish_local_turn(acp_v2::StopReason::Refusal, cx);
        assert_eq!(thread.entries().len(), 1);
    });
    session.fs.insert_file("/a/new", b"created".to_vec()).await;
    session.send(edit("earlier", "/a/new", None, "created"), cx);
    session.assert_changes(1, cx);
    session.reject(cx).await;
    assert!(!session.fs.is_file(Path::new("/a/new")).await);
}

#[gpui::test(iterations = 5)]
async fn one_reload_for_two_writes(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    let buffer = session.open(cx).await;
    session.announce("first", "/a/file", cx);
    session.fs.pause_events();
    session
        .fs
        .insert_file("/a/file", b"middle\n".to_vec())
        .await;
    session.send(edit("first", "/a/file", Some("before"), "middle"), cx);
    session.fs.insert_file("/a/file", b"after\n".to_vec()).await;
    session.send(
        edit("second", "/a/dir/../file", Some("middle"), "after"),
        cx,
    );
    session.assert_changes(0, cx);
    session.fs.unpause_events_and_flush();
    cx.run_until_parked();
    session.assert_changes(1, cx);
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "after\n");
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("restored"),
        "before\n"
    );
}

#[gpui::test]
async fn omitted_old_text_cannot_delete_an_unopened_existing_file(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.send(
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new("overwrite", "Write")
                .kind(acp::ToolKind::Edit)
                .status(acp::ToolCallStatus::InProgress)
                .content(vec![acp::Diff::new("/a/file", "written").into()]),
        ),
        cx,
    );
    assert!(
        session
            .project
            .read_with(cx, |project, cx| project.opened_buffers(cx).is_empty())
    );
    session.fs.insert_file("/a/file", b"written".to_vec()).await;
    session.send(edit("overwrite", "/a/file", None, "written"), cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("preserved"),
        "written"
    );
}

#[gpui::test]
async fn retry_skips_a_file_replaced_by_a_symlink(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    let _buffer = session.open(cx).await;
    session
        .fs
        .insert_file("/a/target", b"before\n".to_vec())
        .await;
    session.fs.pause_events();
    session.send(edit("one", "/a/file", Some("original"), "middle"), cx);
    session
        .fs
        .insert_symlink("/a/file", "/a/target".into())
        .await;
    session.send(edit("two", "/a/file", Some("middle"), "before"), cx);
    session.assert_changes(0, cx);
    session.fs.unpause_events_and_flush();
}

#[gpui::test]
async fn only_proven_creations_are_deleted(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.announce("create", "/a/new", cx);
    session.fs.insert_file("/a/new", b"created".to_vec()).await;
    session.send(edit("create", "/a/new", None, "created"), cx);
    session.send(edit("unknown", "/a/file", None, "before\n"), cx);
    session
        .fs
        .insert_file("/a/empty", b"was empty".to_vec())
        .await;
    session.send(edit("empty", "/a/empty", Some(""), "was empty"), cx);
    session.assert_changes(2, cx);
    session.reject(cx).await;
    assert!(!session.fs.is_file(Path::new("/a/new")).await);
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("preserved"),
        "before\n"
    );
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/empty"))
            .await
            .expect("existing file"),
        ""
    );
}

#[gpui::test]
async fn ambiguous_or_partial_creations_are_not_reviewable(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.announce("partial", "/a/new", cx);
    session
        .fs
        .insert_file("/a/new", b"extra contents".to_vec())
        .await;
    session.send(edit("partial", "/a/new", None, "contents"), cx);
    session
        .fs
        .insert_file("/a/ambiguous", b"aaa".to_vec())
        .await;
    session.send(edit("ambiguous", "/a/ambiguous", Some("old"), "aa"), cx);
    cx.executor().advance_clock(Duration::from_secs(6));
    session.assert_changes(0, cx);
}

#[gpui::test]
async fn a_permission_prompt_invalidates_prior_absence(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    session.announce("create", "/a/new", cx);
    let response = session
        .agent
        .send_request(acp::RequestPermissionRequest::new(
            "session",
            acp::ToolCallUpdate::new("another", acp::ToolCallUpdateFields::new().title("Run")),
            vec![acp::PermissionOption::new(
                "yes",
                "Allow once",
                acp::PermissionOptionKind::AllowOnce,
            )],
        ));
    cx.run_until_parked();
    session.fs.insert_file("/a/new", b"user".to_vec()).await;
    session.thread.update(cx, |thread, cx| {
        let request = thread
            .pending_permission_requests()
            .next()
            .expect("prompt")
            .id;
        thread.authorize_permission_request(
            request,
            acp_thread::SelectedPermissionOutcome::new(
                acp_v2::PermissionOptionId::new("yes"),
                acp_v2::PermissionOptionKind::AllowOnce,
            ),
            cx,
        );
    });
    response.block_task().await.expect("permission");
    session.fs.insert_file("/a/new", b"written".to_vec()).await;
    session.send(edit("create", "/a/new", None, "written"), cx);
    session.assert_changes(0, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/new"))
            .await
            .expect("preserved"),
        "written"
    );
}

#[gpui::test]
async fn deadline_and_disable_cancel_reload_waits(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    let buffer = session.open(cx).await;
    for (id, old, new) in [
        ("timeout", "before", "late"),
        ("disable", "later", "disabled"),
    ] {
        session.fs.pause_events();
        session
            .fs
            .insert_file("/a/file", format!("{new}\n").into_bytes())
            .await;
        session.send(edit(id, "/a/file", Some(old), new), cx);
        if id == "timeout" {
            cx.executor().advance_clock(Duration::from_secs(4));
            session.fs.insert_file("/a/file", b"later\n".to_vec()).await;
            session.send(edit("again", "/a/file", Some("late"), "later"), cx);
            cx.executor().advance_clock(Duration::from_secs(2));
        } else {
            enable(false, cx);
            enable(true, cx);
        }
        session.fs.unpause_events_and_flush();
        cx.run_until_parked();
        assert_eq!(
            buffer.read_with(cx, |buffer, _| buffer.text()),
            if id == "timeout" {
                "later\n"
            } else {
                "disabled\n"
            }
        );
        session.assert_changes(0, cx);
    }
}

#[gpui::test]
async fn reject_preserves_user_save_after_announcement(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    let buffer = session.open(cx).await;
    session.announce("edit", "/a/file", cx);
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "user\n")], None, cx));
    session
        .project
        .update(cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .expect("user save");
    cx.run_until_parked();
    session
        .fs
        .insert_file("/a/file", b"user\nafter\n".to_vec())
        .await;
    session.send(edit("edit", "/a/file", Some("before"), "after"), cx);
    session.assert_changes(1, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("restored"),
        "user\nbefore\n"
    );
}

#[gpui::test]
async fn buffer_writes_already_belong_to_the_agent(cx: &mut TestAppContext) {
    let session = Session::new(true, vec![], cx).await;
    for (id, path) in [("existing", "/a/file"), ("creation", "/a/new")] {
        session.announce(id, path, cx);
        session
            .agent
            .send_request(acp::WriteTextFileRequest::new("session", path, "written\n"))
            .block_task()
            .await
            .expect("write through Zed");
        cx.run_until_parked();
        session.send(
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                id,
                acp::ToolCallUpdateFields::new()
                    .status(acp::ToolCallStatus::Completed)
                    .content(vec![
                        acp::Diff::new(path, "written\n")
                            .old_text((id == "existing").then(|| "incorrect".to_owned()))
                            .into(),
                    ]),
            )),
            cx,
        );
    }
    session.assert_changes(2, cx);
    session.reject(cx).await;
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/file"))
            .await
            .expect("native base"),
        "before\n"
    );
    assert_eq!(
        session
            .fs
            .load(Path::new("/a/new"))
            .await
            .expect("native buffer"),
        ""
    );
}
