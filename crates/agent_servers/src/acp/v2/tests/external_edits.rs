use super::*;
use fs::Fs;
use gpui::UpdateGlobal;
use settings::SettingsStore;

fn diff(id: &str, operation: &str, text: &str) -> acp::ToolCallContent {
    let diff = serde_json::from_value(json!({
        "changes": [{"operation": operation, "path": session_path(&format!("a/{id}"))}],
        "patch": {"format": "git_patch", "text": text}
    }))
    .expect("git patch");
    acp::ToolCallContent::Diff(diff)
}

fn patch(id: &str, operation: &str, text: &str) -> acp::SessionUpdate {
    acp::SessionUpdate::ToolCallUpdate(
        acp::ToolCallUpdate::new(id.to_owned())
            .kind(acp::ToolKind::Edit)
            .status(acp::ToolCallStatus::Completed)
            .content(vec![diff(id, operation, text)]),
    )
}

fn announce(id: &str) -> acp::SessionUpdate {
    acp::SessionUpdate::ToolCallUpdate(
        acp::ToolCallUpdate::new(id.to_owned())
            .kind(acp::ToolKind::Edit)
            .status(acp::ToolCallStatus::InProgress)
            .locations(vec![acp::ToolCallLocation::new(session_path(&format!(
                "a/{id}"
            )))]),
    )
}

fn complete(id: &str) -> acp::SessionUpdate {
    acp::SessionUpdate::ToolCallUpdate(
        acp::ToolCallUpdate::new(id.to_owned()).status(acp::ToolCallStatus::Completed),
    )
}

fn chunk(id: &str) -> acp::SessionUpdate {
    acp::SessionUpdate::ToolCallContentChunk(acp::ToolCallContentChunk::new(
        id.to_owned(),
        diff(id, "modify", "@@ -1 +1 @@\n-before\n+after\n"),
    ))
}

async fn setup(cx: &mut TestAppContext) -> SessionHarness {
    let harness = SessionHarness::new(session_capabilities(), vec![], vec![], cx).await;
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_user_settings(r#"{"agent":{"review_external_agent_edits":true}}"#, cx)
                .expect("agent settings");
        })
    });
    harness
}

#[gpui::test(iterations = 5)]
async fn review_git_patches(cx: &mut TestAppContext) {
    let harness = setup(cx).await;
    let thread = harness.thread(cx).await;
    let (session, log) = thread.read_with(cx, |thread, _| {
        (thread.session_id().clone(), thread.action_log().clone())
    });
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    harness.send_update(&session.0, announce("created"));
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    fs.insert_file(session_path("a/unknown"), b"existing\n".to_vec())
        .await;
    harness.send_update(
        &session.0,
        patch("unknown", "add", "@@ -0,0 +1 @@\n+existing\n"),
    );
    let cases = [
        (
            "several",
            "modify",
            "@@ -0,0 +1 @@\n+top\n@@ -2 +3 @@\n-old\n+new\n",
            "top\nkeep\nnew\n",
            Some("keep\nold\n"),
        ),
        (
            "first",
            "modify",
            "@@ -0,0 +1 @@\n+added\n",
            "added\nend\n",
            Some("end\n"),
        ),
        (
            "middle",
            "modify",
            "@@ -2 +1,0 @@\n-lost\n",
            "one\nthree\n",
            Some("one\nlost\nthree\n"),
        ),
        (
            "start",
            "modify",
            "@@ -1 +0,0 @@\n-lost\n",
            "end\n",
            Some("lost\nend\n"),
        ),
        (
            "created",
            "add",
            "@@ -0,0 +1 @@\n+created\n",
            "created\n",
            None,
        ),
    ];
    for (id, operation, text, after, _) in cases {
        fs.insert_file(session_path(&format!("a/{id}")), after.as_bytes().to_vec())
            .await;
        harness.send_update(&session.0, patch(id, operation, text));
    }
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    assert_eq!(
        log.read_with(cx, |log, cx| log.changed_buffers(cx).count()),
        cases.len()
    );
    log.update(cx, |log, cx| log.reject_all_edits(None, cx))
        .await;
    cx.run_until_parked();
    assert_eq!(
        fs.load(&session_path("a/unknown"))
            .await
            .expect("unproven Add"),
        "existing\n"
    );
    for (id, _, _, _, expected) in cases {
        let path = session_path(&format!("a/{id}"));
        if let Some(expected) = expected {
            assert_eq!(fs.load(&path).await.expect("restored"), expected, "{id}");
        } else {
            assert!(!fs.is_file(&path).await);
        }
    }
}

#[gpui::test]
async fn disabled_review_does_not_open_reported_files(cx: &mut TestAppContext) {
    let harness = SessionHarness::new(session_capabilities(), vec![], vec![], cx).await;
    let thread = harness.thread(cx).await;
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_file(session_path("a/file"), b"after\n".to_vec())
        .await;
    cx.run_until_parked();
    let checks = fs.metadata_call_count();
    harness.send_update(
        "session",
        patch("file", "modify", "@@ -1 +1 @@\n-before\n+after\n"),
    );
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    assert_eq!(fs.metadata_call_count(), checks);
    thread.read_with(cx, |thread, cx| {
        assert!(thread.tool_call(&"file".into()).is_some());
        assert!(thread.project().read(cx).opened_buffers(cx).is_empty());
    });
}

#[gpui::test]
async fn add_cannot_delete_an_unopened_existing_file(cx: &mut TestAppContext) {
    let harness = setup(cx).await;
    let thread = harness.thread(cx).await;
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    let path = session_path("a/file");
    fs.insert_file(&path, b"existing".to_vec()).await;
    harness.send_update(
        "session",
        acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new("file")
                .kind(acp::ToolKind::Edit)
                .status(acp::ToolCallStatus::InProgress)
                .content(vec![diff("file", "add", "@@ -0,0 +1 @@\n+written\n")]),
        ),
    );
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    assert!(
        harness
            .project
            .read_with(cx, |project, cx| project.opened_buffers(cx).is_empty())
    );
    fs.insert_file(&path, b"written\n".to_vec()).await;
    harness.send_update("session", patch("file", "add", "@@ -0,0 +1 @@\n+written\n"));
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    let log = thread.read_with(cx, |thread, _| thread.action_log().clone());
    log.update(cx, |log, cx| log.reject_all_edits(None, cx))
        .await;
    assert_eq!(fs.load(&path).await.expect("preserved"), "written\n");
}

#[gpui::test]
async fn permission_invalidates_absence_across_the_connection(cx: &mut TestAppContext) {
    let harness = setup(cx).await;
    let parent = harness.thread(cx).await;
    harness.send_update(
        "session",
        acp::SessionUpdate::SubagentUpdate(acp::SubagentUpdate::new("child")),
    );
    harness.drain_updates(cx).await;
    let child = parent
        .read_with(cx, |thread, _| thread.subagent(&"child".into()).cloned())
        .expect("subagent");
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    for (file, writer, requester) in [
        ("same", &parent, &parent),
        ("parent", &parent, &child),
        ("child", &child, &parent),
    ] {
        let writer_id = writer.read_with(cx, |thread, _| thread.session_id().clone());
        let requester_id = requester.read_with(cx, |thread, _| thread.session_id().clone());
        let path = session_path(&format!("a/{file}"));
        harness.send_update(&writer_id.0, announce(file));
        harness.drain_updates(cx).await;
        cx.run_until_parked();
        let permission = harness
            .agent
            .send_request(acp::RequestPermissionRequest::new(
                requester_id,
                "Run",
                vec![acp::PermissionOption::new(
                    "allow",
                    "Allow",
                    acp::PermissionOptionKind::AllowOnce,
                )],
            ));
        harness.drain_updates(cx).await;
        fs.insert_file(&path, b"user".to_vec()).await;
        requester.update(cx, |thread, cx| {
            let request = thread
                .pending_permission_requests()
                .next()
                .expect("prompt")
                .id;
            thread.select_permission_option(request, "allow".into(), cx);
        });
        bounded(permission.block_task(), cx)
            .await
            .expect("permission");
        fs.insert_file(&path, b"written\n".to_vec()).await;
        harness.send_update(
            &writer_id.0,
            patch(file, "add", "@@ -0,0 +1 @@\n+written\n"),
        );
        harness.drain_updates(cx).await;
        cx.run_until_parked();
        let log = writer.read_with(cx, |thread, _| thread.action_log().clone());
        log.update(cx, |log, cx| log.reject_all_edits(None, cx))
            .await;
        assert_eq!(
            fs.load(&path).await.expect("preserved"),
            "written\n",
            "{file}"
        );
    }
}

#[gpui::test]
async fn live_chunk_after_completion_is_reviewed(cx: &mut TestAppContext) {
    let harness = setup(cx).await;
    let thread = harness.thread(cx).await;
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    let path = session_path("a/file");
    fs.insert_file(&path, b"after\n".to_vec()).await;
    harness.send_update("session", complete("file"));
    harness.send_update("session", chunk("file"));
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    let log = thread.read_with(cx, |thread, _| thread.action_log().clone());
    log.update(cx, |log, cx| log.reject_all_edits(None, cx))
        .await;
    assert_eq!(fs.load(&path).await.expect("restored"), "before\n");
}

#[gpui::test]
async fn replay_does_not_open_a_buffer(cx: &mut TestAppContext) {
    let harness = setup(cx).await;
    let fs = harness
        .project
        .read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_file(session_path("a/file"), b"after\n".to_vec())
        .await;
    let loading = harness.reopen(true, cx);
    let (_, responder) = bounded(harness.resume_requests.recv(), cx)
        .await
        .expect("resume");
    harness.send_update(
        "saved",
        patch("file", "modify", "@@ -1 +1 @@\n-before\n+after\n"),
    );
    fs.insert_file(session_path("a/history"), b"after\n".to_vec())
        .await;
    harness.send_update("saved", chunk("history"));
    responder
        .respond(acp::ResumeSessionResponse::new())
        .expect("resumed");
    let thread = bounded(loading, cx).await.expect("thread");
    harness.send_update("saved", complete("history"));
    harness.drain_updates(cx).await;
    cx.run_until_parked();
    thread.read_with(cx, |thread, cx| {
        assert!(thread.tool_call(&"file".into()).is_some());
        assert!(thread.tool_call(&"history".into()).is_some());
        assert!(thread.project().read(cx).opened_buffers(cx).is_empty());
    });
}

#[gpui::test]
async fn remote_sessions_skip_review(cx: &mut TestAppContext, server: &mut TestAppContext) {
    use client::proto;
    use remote::RemoteClient;

    let mut harness = setup(cx).await;
    cx.update(|cx| release_channel::init("0.0.0".parse().expect("version"), cx));
    server.update(|cx| release_channel::init("0.0.0".parse().expect("version"), cx));
    let (options, connection, guard) = RemoteClient::fake_server(cx, server);
    let handler = server.new(|_| ());
    connection.add_request_handler::<proto::Ping, _, _, _>(handler.downgrade(), |_, _, _| async {
        Ok(proto::Ack {})
    });
    drop(guard);
    let remote = RemoteClient::connect_mock(options, cx).await;
    harness.project = cx.update(|cx| {
        let project = harness.project.read(cx);
        Project::remote(
            remote,
            project.client(),
            project.managed_resources().expect("resources").clone(),
            project.user_store(),
            project.languages().clone(),
            project.fs().clone(),
            false,
            cx,
        )
    });
    let thread = harness.thread(cx).await;
    let id = thread.read_with(cx, |thread, _| thread.session_id().clone());
    harness.send_update(
        &id.0,
        patch("file", "modify", "@@ -1 +1 @@\n-before\n+after\n"),
    );
    harness.drain_updates(cx).await;
    assert!(
        harness
            .client
            .sessions
            .borrow()
            .get(&id)
            .expect("remote session")
            .external_edits
            .is_none()
    );
    assert!(thread.read_with(cx, |thread, _| thread.tool_call(&"file".into()).is_some()));
}
