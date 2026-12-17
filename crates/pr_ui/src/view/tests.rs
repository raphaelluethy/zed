use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response, http::header};
use serde_json::json;

use super::*;
use crate::tests::{connect, open, setup};

#[gpui::test]
async fn only_comment_on_diff_lines_and_context(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.method(), "GET", "no comment should be posted");
        let path = request.uri().path().trim_start_matches("/repos/org/app/");
        let body = match path {
            "/user" => json!({"login":"alice"}),
            "pulls" | "pulls/5/comments" => json!([]),
            "pulls/5" => {
                json!({"number":5,"title":"Update","state":"open","updated_at":"today","created_at":"yesterday","html_url":"https://github.com/org/app/pull/5","base":{"ref":"main","sha":"1".repeat(40)},"head":{"ref":"topic","sha":"2".repeat(40)}})
            }
            path if path.starts_with("compare/") => {
                json!({"merge_base_commit":{"sha":"3".repeat(40)}})
            }
            "pulls/5/files" => {
                json!([{"filename":"numbers","sha":"4".repeat(40),"status":"modified","additions":1,"deletions":1,"patch":"@@ -12,7 +12,7 @@\n 12\n 13\n 14\n-15\n+changed\n 16\n 17\n 18"}])
            }
            "contents/numbers"
                if request.uri().query()
                    == Some("ref=3333333333333333333333333333333333333333") =>
            {
                json!({"sha":"5".repeat(40),"content":"MDEKMDIKMDMKMDQKMDUKMDYKMDcKMDgKMDkKMTAKMTEKMTIKMTMKMTQKMTUKMTYKMTcKMTgKMTkKMjAK","encoding":"base64"})
            }
            "contents/numbers" => {
                json!({"sha":"4".repeat(40),"content":"MDEKMDIKMDMKMDQKMDUKMDYKMDcKMDgKMDkKMTAKMTEKMTIKMTMKMTQKY2hhbmdlZAoxNgoxNwoxOAoxOQoyMAo=","encoding":"base64"})
            }
            _ => panic!("unexpected request {path}"),
        };
        Ok(Response::new(AsyncBody::from(body.to_string())))
    });
    let (workspace, panel, cx) =
        setup("git@github.com:org/app.git", client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let session = loader.read(cx).session.clone().expect("connected");
        let languages = workspace.project().read(cx).languages().clone();
        let view = cx.new(|cx| PullRequestView::new(session, 5, languages, window, cx));
        workspace.add_item_to_center(Box::new(view.clone()), window, cx);
        view
    });
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        let editor = view.editor.clone().expect("loaded numbers");
        for (row, enabled) in [(0, false), (10, false), (19, false), (11, true)] {
            editor.update(cx, |editor, cx| {
                let point = language::Point::new(row, 0);
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges([point..point])
                });
            });
            view.comment(window, cx);
            assert_eq!(view.composer.is_some(), enabled, "display row {row}");
        }
        view.pick_reviewers(window, cx);
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| matches!(
        view.composer,
        Some((ReviewAction::Comment { line: 12, .. }, _))
    )));
}

#[gpui::test]
async fn review_paged_renames_and_reuse_blobs(cx: &mut TestAppContext) {
    let reads = Arc::new(AtomicUsize::default());
    let writes = Arc::new(AtomicUsize::default());
    let response_gate = Arc::new(async_lock::Semaphore::new(0));
    let client = FakeHttpClient::create({
        let reads = reads.clone();
        let writes = writes.clone();
        let response_gate = response_gate.clone();
        move |request| {
            let reads = reads.clone();
            let writes = writes.clone();
            let response_gate = response_gate.clone();
            async move {
                if request.method() == "POST" {
                    if request.uri().path() == "/repos/org/app/pulls/5/comments/7/replies" {
                        return Ok(Response::new(AsyncBody::from("{}")));
                    }
                    assert_eq!(request.uri().path(), "/repos/org/app/pulls/5/reviews");
                    assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer sample");
                    writes.fetch_add(1, Ordering::SeqCst);
                    let _permit = response_gate.acquire().await;
                    return Ok(Response::new(AsyncBody::from("{}")));
                }
                assert_eq!(request.method(), "GET");
                let mut response = Response::builder();
                let path = request.uri().path().trim_start_matches("/repos/org/app/");
                let body = match path {
                    "/user" if request.headers()[header::AUTHORIZATION] == "Bearer work" => {
                        json!({"login":"bob"})
                    }
                    "/user" => json!({"login":"alice"}),
                    "pulls" => json!([]),
                    "pulls/5/comments" => json!([
                        {"id":6,"path":"a/new","body":"Context","created_at":"today","html_url":"https://github.com/org/app/pull/5","line":2,"side":"LEFT"},
                        {"id":7,"path":"unchanged","body":"Question","created_at":"today","html_url":"https://github.com/org/app/pull/5","line":2,"side":"RIGHT"},
                        {"id":8,"in_reply_to_id":7,"path":"unchanged","body":"Answer","created_at":"today","html_url":"https://github.com/org/app/pull/5"},
                        {"id":9,"path":"vanished","body":"Missing","created_at":"today","html_url":"https://github.com/org/app/pull/5","line":1,"side":"RIGHT"},
                        {"id":10,"path":"unchanged","body":"Past end","created_at":"today","html_url":"https://github.com/org/app/pull/5","line":4,"side":"RIGHT"}
                    ]),
                    "contents/vanished" => {
                        return Ok(response.status(404).body(AsyncBody::empty())?);
                    }
                    "contents/unchanged" => {
                        json!({"sha":"6".repeat(40),"content":"YQpiCmMK","encoding":"base64"})
                    }
                    "pulls/5" => {
                        json!({"number":5,"title":"Rename","state":"open","updated_at":"today","created_at":"yesterday","html_url":"https://github.com/org/app/pull/5","base":{"ref":"main","sha":"1".repeat(40)},"head":{"ref":"topic","sha":"2".repeat(40)}})
                    }
                    path if path.starts_with("compare/") => {
                        assert_eq!(
                            reads.load(Ordering::SeqCst),
                            0,
                            "writes must not reload the diff"
                        );
                        json!({"merge_base_commit":{"sha":"3".repeat(40)}})
                    }
                    "pulls/5/files" if request.uri().query() == Some("page=2") => {
                        json!([{"filename":"other","sha":"4".repeat(40),"status":"added","additions":1,"deletions":0}])
                    }
                    "pulls/5/files" => {
                        response=response.header(header::LINK,"<https://api.github.com/repos/org/app/pulls/5/files?page=2>; rel=\"next\"");
                        json!([{"filename":"a/new","previous_filename":"a/old","status":"renamed","sha":"4".repeat(40),"additions":1,"deletions":1}])
                    }
                    "contents/a/old" => {
                        assert_eq!(
                            request.uri().query(),
                            Some("ref=3333333333333333333333333333333333333333")
                        );
                        reads.fetch_add(1, Ordering::SeqCst);
                        json!({"sha":"5".repeat(40),"content":"YQpiCmMK","encoding":"base64"})
                    }
                    "contents/a/new" => {
                        reads.fetch_add(1, Ordering::SeqCst);
                        json!({"sha":"4".repeat(40),"content":"eAphCmIKYwo=","encoding":"base64"})
                    }
                    _ => panic!("unexpected request {path}"),
                };
                Ok(response.body(AsyncBody::from(body.to_string()))?)
            }
        }
    });
    let (workspace, panel, cx) =
        setup("git@github.com:org/app.git", client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let session = loader.read(cx).session.clone().expect("connected");
        let view = PullRequestView::open(&session, 5, workspace, window, cx);
        assert_eq!(
            PullRequestView::open(&session, 5, workspace, window, cx),
            view
        );
        view
    });
    cx.run_until_parked();
    for index in [0, 1, 0] {
        view.update_in(cx, |view, window, cx| view.select(index, window, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.error, None);
            let editor = view.editor.as_ref().expect("file diff").read(cx);
            assert!(editor.read_only(cx));
            assert_eq!(editor.text(cx), "x\na\nb\nc\n");
        });
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    let renamed = view
        .read_with(cx, |view, _| view.editor.clone())
        .expect("renamed file");
    renamed.update_in(cx, |editor, window, cx| {
        let snapshot = editor.snapshot(window, cx);
        let rows = snapshot
            .blocks_in_range(editor::display_map::DisplayRow(0)..snapshot.max_point().row())
            .map(|(row, _)| row.0)
            .collect::<Vec<_>>();
        assert_eq!(rows, [3], "base line 2 is head line 3 after inserting x");
        let point = language::Point::new(2, 0);
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([point..point])
        });
    });
    view.update_in(cx, |view, window, cx| {
        view.comment(window, cx);
        assert!(matches!(
            view.composer.take(),
            Some((
                ReviewAction::Comment {
                    line: 3,
                    base_line: Some(2),
                    ..
                },
                _
            ))
        ));
    });
    view.update_in(cx, |view, window, cx| view.select(3, window, cx));
    cx.run_until_parked();
    let fallback = view
        .read_with(cx, |view, _| view.editor.clone())
        .expect("missing file");
    fallback.update_in(cx, |editor, window, cx| {
        let snapshot = editor.snapshot(window, cx);
        let rows = snapshot
            .blocks_in_range(editor::display_map::DisplayRow(0)..snapshot.max_point().row())
            .map(|(row, _)| row.0)
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [1, 2],
            "outside group heading and missing file thread"
        );
    });
    view.update_in(cx, |view, window, cx| view.select(2, window, cx));
    cx.run_until_parked();
    let editor = view
        .read_with(cx, |view, _| view.editor.clone())
        .expect("unchanged file");
    editor.update_in(cx, |editor, window, cx| {
        let snapshot = editor.snapshot(window, cx);
        let rows = snapshot
            .blocks_in_range(editor::display_map::DisplayRow(0)..snapshot.max_point().row())
            .map(|(row, _)| row.0)
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [2, 12, 13],
            "line 2 thread, outside group heading and past-end thread"
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.comment(window, cx);
        assert!(view.composer.is_none());
        view.compose(ReviewAction::Reply("7".into()), window, cx)
    });
    cx.run_until_parked();
    cx.simulate_input("Reply");
    view.update_in(cx, PullRequestView::submit);
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.message.as_deref(), Some("Submitted"));
        view.compose(ReviewAction::Approve, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_input("Review draft");
    view.update_in(cx, PullRequestView::submit);
    cx.run_until_parked();
    connect(&panel, "work", cx);
    view.read_with(cx, |view, cx| {
        let Some((_, Some(draft))) = &view.composer else {
            panic!("lost review draft")
        };
        assert!(draft.read(cx).read_only(cx));
        assert_eq!(draft.read(cx).text(cx), "Review draft");
    });
    response_gate.add_permits(1);
    cx.run_until_parked();
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.read_with(cx, |view, _| view.message.clone())
            .as_deref(),
        Some("Submitted as alice")
    );
}
