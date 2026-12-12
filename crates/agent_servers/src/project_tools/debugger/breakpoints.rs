use gpui::{App, Entity, Task};
use project::{
    Project, ProjectPath,
    debugger::breakpoint_store::{
        Breakpoint, BreakpointEditAction, BreakpointStore, BreakpointWithPosition,
    },
};
use serde_json::json;
use text::Point;
use util::rel_path::RelPath;

use crate::project_tools::{
    check_access,
    location::{lookup, open_file, visible_path},
};

fn matches_file(project: &Project, path: &str, target: &ProjectPath, cx: &App) -> bool {
    project
        .entry_for_path(target, cx)
        .is_some_and(|entry| !entry.is_hidden)
        && RelPath::from_unix_str(path)
            .is_ok_and(|relative| lookup(project, relative, cx).as_ref() == Ok(target))
}

pub(super) fn list(project: &Entity<Project>, cx: &App) -> Result<String, String> {
    check_access(project, true, cx)?;
    let project = project.read(cx);
    let store = project.breakpoint_store();
    let files = store.read(cx).all_source_breakpoints(cx);
    let rows = files.into_iter().filter_map(|(absolute_path, mut breakpoints)| {
        let target = project.project_path_for_absolute_path(&absolute_path, cx)?;
        let path = visible_path(project, &target, cx)?;
        if !matches_file(project, &path, &target, cx) {
            return None;
        }
        breakpoints.sort_by_key(|breakpoint| breakpoint.row);
        Some(breakpoints.into_iter().map(move |breakpoint| {
            json!({
                "path": path,
                "line": u64::from(breakpoint.row) + 1,
                "enabled": breakpoint.state.is_enabled(),
                "custom": breakpoint.condition.is_some() || breakpoint.hit_condition.is_some() || breakpoint.message.is_some(),
            })
        }))
    });
    Ok(super::rows(rows.flatten()))
}

pub(super) fn set(
    project: &Entity<Project>,
    path: &str,
    line: u32,
    enabled: bool,
    cx: &mut App,
) -> Task<Result<String, String>> {
    let Some(row) = line.checked_sub(1) else {
        return Task::ready(Err("Breakpoint lines start at 1".into()));
    };
    let project = project.clone();
    let path = path.to_owned();
    cx.spawn(async move |cx| {
        cx.update(|cx| check_access(&project, true, cx))?;
        let buffer = open_file(&project, &path, cx).await?;
        cx.update(|cx| {
            check_access(&project, true, cx)?;
            let project = project.read(cx);
            let file = buffer
                .read(cx)
                .file()
                .ok_or("Breakpoint file is unavailable")?;
            let target = ProjectPath::from_file(file.as_ref(), cx);
            if !matches_file(project, &path, &target, cx) {
                return Err("Breakpoint path is no longer a unique visible file".into());
            }
            let absolute_path = BreakpointStore::abs_path_from_buffer(&buffer, cx)
                .ok_or("Breakpoint file is unavailable")?;
            let snapshot = buffer.read(cx).text_snapshot();
            if row > snapshot.max_point().row {
                return Err(format!("Line {line} is past the end of the file"));
            }

            let store = project.breakpoint_store();
            let mut existing = None;
            for breakpoint in store.read(cx).breakpoints_from_path(&absolute_path) {
                if !snapshot.can_resolve(&breakpoint.position) {
                    return Err("Breakpoint belongs to a different buffer".into());
                }
                if breakpoint.position.summary::<Point>(&snapshot).row != row {
                    continue;
                }
                if existing.is_some()
                    || breakpoint.bp.message.is_some()
                    || breakpoint.bp.condition.is_some()
                    || breakpoint.bp.hit_condition.is_some()
                {
                    return Err("Cannot change custom or multiple breakpoints on this line".into());
                }
                existing = Some(breakpoint);
            }

            // Toggle compares the full anchor, which may have moved away from column zero after edits.
            let (breakpoint, action) = match (existing, enabled) {
                (Some(breakpoint), false) => (breakpoint, BreakpointEditAction::Toggle),
                (Some(breakpoint), true) if breakpoint.bp.is_disabled() => {
                    (breakpoint, BreakpointEditAction::InvertState)
                }
                (None, true) => (
                    BreakpointWithPosition {
                        position: snapshot.anchor_after(Point::new(row, 0)),
                        bp: Breakpoint::new_standard(),
                    },
                    BreakpointEditAction::Toggle,
                ),
                _ => return Ok(format!("No change at {path}:{line}")),
            };
            store.update(cx, |store, cx| {
                store.toggle_breakpoint(buffer, breakpoint, action, cx)
            });
            let change = if enabled { "Set" } else { "Removed" };
            Ok(format!("{change} breakpoint at {path}:{line}"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::trusted_worktrees::{self, PathTrust, TrustedWorktrees};
    use settings::SettingsStore;
    use util::path;

    async fn test_project(cx: &mut TestAppContext) -> Entity<Project> {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
        });
        let filesystem = FakeFs::new(cx.executor());
        filesystem
            .insert_tree(
                path!("/"),
                json!({
                    "app": {
                        "src": {"main.rs": "one\ntwo"},
                        "shared.rs": "first",
                        "secret.key": "private",
                    },
                    "lib": {"shared.rs": "second"},
                    "outside": {"file.rs": "external"},
                }),
            )
            .await;
        filesystem
            .insert_symlink(path!("/app/link.rs"), path!("/outside/file.rs").into())
            .await;
        filesystem
            .insert_symlink(path!("/app/alias"), path!("/app/src").into())
            .await;
        Project::test(
            filesystem,
            [path!("/app").as_ref(), path!("/lib").as_ref()],
            cx,
        )
        .await
    }

    #[gpui::test]
    async fn debugger_breakpoints_are_idempotent_and_follow_edits(cx: &mut TestAppContext) {
        let project = test_project(cx).await;
        for path in ["src/main.rs", "app/src/main.rs"] {
            cx.update(|cx| set(&project, path, 2, true, cx))
                .await
                .expect("set breakpoint");
        }
        let output = cx
            .update(|cx| list(&project, cx))
            .expect("list breakpoints");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).expect("one breakpoint"),
            json!({"path": "app/src/main.rs", "line": 2, "enabled": true, "custom": false})
        );
        let buffer = open_file(&project, "src/main.rs", &mut cx.to_async())
            .await
            .expect("live buffer");
        buffer.update(cx, |buffer, cx| {
            buffer.edit([(4..4, "inserted\n    ")], None, cx);
        });
        for _ in 0..2 {
            cx.update(|cx| set(&project, "src/main.rs", 3, false, cx))
                .await
                .expect("remove breakpoint");
        }
        assert!(project.read_with(cx, |project, cx| {
            project.breakpoint_store().read(cx).is_empty()
        }));
    }

    #[gpui::test]
    async fn debugger_breakpoints_preserve_custom_settings_and_omit_private_files(
        cx: &mut TestAppContext,
    ) {
        let project = test_project(cx).await;
        let store = project.read_with(cx, |project, _| project.breakpoint_store());
        for path in ["app/src/main.rs", "app/secret.key"] {
            let target = project
                .read_with(cx, |project, cx| project.find_project_path(path, cx))
                .expect("indexed file");
            let buffer = project
                .update(cx, |project, cx| project.open_buffer(target, cx))
                .await
                .expect("open fixture");
            store.update(cx, |store, cx| {
                let position = buffer.read(cx).text_snapshot().anchor_after(0);
                let breakpoint = BreakpointWithPosition {
                    position,
                    bp: Breakpoint::new_log("sensitive log"),
                };
                store.toggle_breakpoint(buffer, breakpoint, BreakpointEditAction::Toggle, cx);
            });
        }
        let before = store.read_with(cx, |store, _| store.all_breakpoints());
        for enabled in [true, false] {
            assert!(
                cx.update(|cx| set(&project, "src/main.rs", 1, enabled, cx))
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            before,
            store.read_with(cx, |store, _| store.all_breakpoints())
        );
        let output = cx
            .update(|cx| list(&project, cx))
            .expect("list breakpoints");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).expect("one visible breakpoint"),
            json!({"path": "app/src/main.rs", "line": 1, "enabled": true, "custom": true})
        );
    }

    #[gpui::test]
    async fn debugger_breakpoints_reject_unsafe_paths_lines_and_projects(cx: &mut TestAppContext) {
        let project = test_project(cx).await;
        for (path, line) in [
            ("src/main.rs", 0),
            ("src/main.rs", 3),
            ("shared.rs", 1),
            ("secret.key", 1),
            ("link.rs", 1),
            ("alias/main.rs", 1),
            ("missing.rs", 1),
            ("src", 1),
            ("../outside/file.rs", 1),
            ("/app/src/main.rs", 1),
        ] {
            assert!(
                cx.update(|cx| set(&project, path, line, true, cx))
                    .await
                    .is_err(),
                "{path}:{line}"
            );
        }
        cx.update(|cx| {
            let project = project.read(cx);
            assert!(project.breakpoint_store().read(cx).is_empty());
            let store = project.worktree_store().downgrade();
            let worktree = project
                .visible_worktrees(cx)
                .next()
                .expect("visible worktree")
                .read(cx)
                .id();
            trusted_worktrees::init(Default::default(), cx);
            let trusted = TrustedWorktrees::try_get_global(cx).expect("trust store");
            trusted.update(cx, |trusted, cx| {
                trusted.restrict(
                    store,
                    [PathTrust::Worktree(worktree)].into_iter().collect(),
                    cx,
                );
            });
        });
        assert!(cx.update(|cx| list(&project, cx)).is_err());
        assert!(
            cx.update(|cx| set(&project, "src/main.rs", 1, true, cx))
                .await
                .is_err()
        );
    }
}
