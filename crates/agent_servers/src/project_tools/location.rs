use gpui::{App, AsyncApp, Entity};
use language::{Buffer, DiskState};
use project::{File, Project, ProjectEntryId, ProjectPath, WorktreeSettings};
use settings::Settings;
use text::{Anchor, Point};
use util::rel_path::RelPath;

fn checked_path(
    project: &Project,
    path: &ProjectPath,
    expected: Option<ProjectEntryId>,
    cx: &App,
) -> Option<String> {
    let worktree = project.worktree_for_id(path.worktree_id, cx)?;
    let worktree = worktree.read(cx);
    if !worktree.is_visible() {
        return None;
    }

    let entry = worktree.entry_for_path(&path.path)?;
    if !entry.is_file() || expected.is_some_and(|id| id != entry.id) {
        return None;
    }
    for ancestor in path.path.ancestors() {
        let entry = worktree.entry_for_path(ancestor)?;
        if entry.is_private || entry.is_external || entry.is_fifo || entry.canonical_path.is_some()
        {
            return None;
        }
    }

    // Sharing a private file with collaborators doesn't grant access to agents.
    let relative = if path.path.is_empty() {
        worktree.root_name()
    } else {
        &path.path
    };
    for settings in [
        WorktreeSettings::get_global(cx),
        WorktreeSettings::get(Some(path.into()), cx),
    ] {
        if settings.is_path_private(relative) || settings.is_path_excluded(relative) {
            return None;
        }
    }
    Some(
        worktree
            .root_name()
            .join(&path.path)
            .as_unix_str()
            .to_owned(),
    )
}

pub(super) fn visible_path(project: &Project, path: &ProjectPath, cx: &App) -> Option<String> {
    checked_path(project, path, None, cx)
}

pub(super) fn display_path(project: &Project, buffer: &Buffer, cx: &App) -> Option<String> {
    let file = File::from_dyn(buffer.file())?;
    if file.is_private || !matches!(file.disk_state, DiskState::Present { .. }) {
        return None;
    }
    let path = ProjectPath::from_file(file, cx);
    checked_path(project, &path, Some(file.entry_id?), cx)
}

pub(super) fn lookup(project: &Project, path: &RelPath, cx: &App) -> Result<ProjectPath, String> {
    let mut found = None;
    for worktree in project.visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        let stripped = path
            .strip_prefix(worktree.root_name())
            .ok()
            .filter(|relative| *relative != path);
        for candidate in std::iter::once(path).chain(stripped) {
            let Some(entry) = worktree
                .entry_for_path(candidate)
                .filter(|entry| entry.is_file())
            else {
                continue;
            };
            if found.is_some() {
                return Err("Ambiguous file path. Include the project folder name.".into());
            }
            found = Some(ProjectPath {
                worktree_id: worktree.id(),
                path: entry.path.clone(),
            });
        }
    }
    found
        .filter(|path| visible_path(project, path, cx).is_some())
        .ok_or_else(|| "Expected an indexed, non-private regular file in the project".into())
}

pub(super) async fn open_file(
    project: &Entity<Project>,
    path: &str,
    cx: &mut AsyncApp,
) -> Result<Entity<Buffer>, String> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| matches!(part, "." | ".." | ""))
    {
        return Err("Expected a project-relative path with forward slashes".into());
    }
    let relative = RelPath::from_unix_str(path).map_err(|error| error.to_string())?;
    let path = project.read_with(cx, |project, cx| lookup(project, relative, cx))?;

    // The worktree may not have observed a deletion or a symlink replacement yet.
    // Never resolve a remote project's paths against the client's filesystem.
    let local = project.read_with(cx, |project, cx| {
        let worktree = project.worktree_for_id(path.worktree_id, cx)?;
        let worktree = worktree.read(cx);
        worktree.as_local()?;
        Some((project.fs().clone(), worktree.abs_path()))
    });
    if let Some((filesystem, root)) = local {
        let file = root.join(path.path.as_std_path());
        let (root, target, metadata) = futures::try_join!(
            filesystem.canonicalize(&root),
            filesystem.canonicalize(&file),
            filesystem.metadata(&file),
        )
        .map_err(|_| "File is no longer available in the project".to_string())?;
        if target != root.join(path.path.as_std_path())
            || !metadata.is_some_and(|file| !file.is_symlink && !file.is_dir && !file.is_fifo)
            || !filesystem.is_file(&file).await
        {
            return Err("Cannot query a symbolic link or non-regular file".into());
        }
    }

    let buffer = project
        .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
        .await
        .map_err(|error| format!("Could not open project file: {error}"))?;
    let valid = project.read_with(cx, |project, cx| {
        let buffer = buffer.read(cx);
        buffer
            .file()
            .is_some_and(|file| ProjectPath::from_file(file.as_ref(), cx) == path)
            && display_path(project, buffer, cx).is_some()
    });
    if !valid {
        return Err("File changed or became inaccessible while opening it".into());
    }
    Ok(buffer)
}

/// Resolves a one-based line and column to an anchor. Agents often get the column of a
/// symbol slightly wrong or omit it on lines that repeat the symbol, so a symbol snaps
/// to its occurrence nearest the column (or the first one), with a note saying so.
pub(super) fn position(
    buffer: &Buffer,
    line: u32,
    column: Option<u32>,
    symbol: Option<&str>,
) -> Result<(Anchor, Option<String>), String> {
    let snapshot = buffer.snapshot();
    let row = line
        .checked_sub(1)
        .filter(|row| *row <= snapshot.max_point().row)
        .ok_or_else(|| format!("Line {line} is outside the file. Lines start at 1."))?;
    let length = snapshot.line_len(row);
    if length > 256 * 1024 {
        return Err("Line is too long for a symbol query".into());
    }
    if symbol.is_some_and(|name| name.is_empty() || name.contains(['\r', '\n'])) {
        return Err("Provide a non-empty symbol on one line".into());
    }
    let line_text: String = snapshot
        .text_for_range(Point::new(row, 0)..Point::new(row, length))
        .collect();
    if column == Some(0) {
        return Err("Columns start at 1".into());
    }
    let (offset, note) = match (column, symbol) {
        (_, Some(symbol)) => {
            let mut occurrences = line_text
                .match_indices(symbol)
                .map(|(offset, _)| (offset, line_text[..offset].chars().count() as u32 + 1))
                .collect::<Vec<_>>();
            // Prefer whole identifiers, so "value" doesn't match inside "format_value".
            let is_word = |character: char| character.is_alphanumeric() || character == '_';
            let whole = occurrences
                .iter()
                .copied()
                .filter(|(offset, _)| {
                    (!symbol.starts_with(is_word) || !line_text[..*offset].ends_with(is_word))
                        && (!symbol.ends_with(is_word)
                            || !line_text[offset + symbol.len()..].starts_with(is_word))
                })
                .collect::<Vec<_>>();
            if !whole.is_empty() {
                occurrences = whole;
            }
            let length = symbol.chars().count() as u32;
            // A column inside an occurrence selects it; min_by_key keeps the first of ties.
            let (offset, used_column) = match column {
                Some(column) => occurrences.iter().min_by_key(|(_, start)| {
                    let end = start + length - 1;
                    (
                        column.saturating_sub(end).max(start.saturating_sub(column)),
                        start.abs_diff(column),
                    )
                }),
                None => occurrences.first(),
            }
            .copied()
            .ok_or_else(|| format!("Symbol not found on line {line}"))?;
            let others = occurrences
                .iter()
                .filter(|(other, _)| *other != offset)
                .map(|(_, column)| column.to_string())
                .collect::<Vec<_>>();
            let mut note = Vec::new();
            if let Some(column) = column.filter(|column| *column != used_column) {
                note.push(format!(
                    "Used {symbol:?} at column {used_column}, nearest to column {column}."
                ));
            } else if !others.is_empty() {
                note.push(format!("Used {symbol:?} at column {used_column}."));
            }
            if !others.is_empty() {
                note.push(format!(
                    "It also occurs at column {} on line {line}.",
                    others.join(", ")
                ));
            }
            (offset, (!note.is_empty()).then(|| note.join(" ")))
        }
        (Some(column), None) => {
            let offset = line_text
                .char_indices()
                .map(|(offset, _)| offset)
                .chain(std::iter::once(line_text.len()))
                .nth(column as usize - 1)
                .ok_or_else(|| format!("Column {column} is outside line {line}"))?;
            (offset, None)
        }
        (None, None) => (0, None),
    };
    Ok((snapshot.anchor_before(Point::new(row, offset as u32)), note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::{FakeFs, Fs as _};
    use gpui::{AppContext as _, TestAppContext};
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::PathBuf;
    use text::ToPoint as _;
    use util::path;

    #[gpui::test]
    async fn lsp_query_resolves_existing_project_files_and_live_positions(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
        });
        let filesystem = FakeFs::new(cx.executor());
        filesystem
            .insert_tree(
                path!("/"),
                json!({
                    "first": {"lib.rs": "original", "secret.key": "private", "src":{"file.rs":"ok"}},
                    "second": {"lib.rs": "second"},
                    "outside": {"external.rs": "external"}
                }),
            )
            .await;
        filesystem
            .insert_symlink(
                path!("/first/link.rs"),
                PathBuf::from(path!("/outside/external.rs")),
            )
            .await;
        filesystem
            .insert_symlink(path!("/first/shortcut"), PathBuf::from(path!("/first/src")))
            .await;
        let project = Project::test(
            filesystem.clone(),
            [path!("/first").as_ref(), path!("/second").as_ref()],
            cx,
        )
        .await;

        for path in [
            "lib.rs",
            "first/missing.rs",
            "first/secret.key",
            "first/link.rs",
            "shortcut/file.rs",
            "first/src",
            "/first/lib.rs",
            "../first/lib.rs",
            "first/../second/lib.rs",
            "first\\lib.rs",
            "C:/first/lib.rs",
        ] {
            assert!(
                open_file(&project, path, &mut cx.to_async()).await.is_err(),
                "{path}"
            );
        }
        assert!(
            project
                .read_with(cx, |project, cx| project.opened_buffers(cx))
                .is_empty()
        );

        let buffer = open_file(&project, "first/lib.rs", &mut cx.to_async())
            .await
            .expect("unambiguous root-prefixed path");
        buffer.update(cx, |buffer, cx| {
            buffer.edit([(0..8, "🦀 λ\nfoo foo")], None, cx);
        });
        let opened = open_file(&project, "first/lib.rs", &mut cx.to_async())
            .await
            .expect("reopen live buffer");
        assert_eq!(opened, buffer);
        opened.read_with(cx, |buffer, cx| {
            assert_eq!(
                display_path(project.read(cx), buffer, cx).as_deref(),
                Some("first/lib.rs")
            );
            let (anchor, _) = position(buffer, 1, Some(3), Some("λ")).expect("Unicode column");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 5));
            assert_eq!(position(buffer, 1, None, Some("λ")), Ok((anchor, None)));
            assert!(position(buffer, 1, Some(4), None).is_ok());
            assert!(position(buffer, 0, None, None).is_err());
            assert!(position(buffer, 3, None, None).is_err());
            assert!(position(buffer, 1, Some(0), None).is_err());
            assert!(position(buffer, 1, Some(5), None).is_err());
            assert!(position(buffer, 1, None, Some("")).is_err());
            assert!(position(buffer, 2, None, Some("bar")).is_err());
        });

        filesystem.pause_events();
        filesystem
            .remove_file(path!("/first/src/file.rs").as_ref(), Default::default())
            .await
            .expect("remove indexed file");
        assert!(
            open_file(&project, "src/file.rs", &mut cx.to_async())
                .await
                .is_err()
        );
        filesystem
            .insert_symlink(
                path!("/first/src/file.rs"),
                PathBuf::from(path!("/outside/external.rs")),
            )
            .await;
        assert!(
            open_file(&project, "src/file.rs", &mut cx.to_async())
                .await
                .is_err()
        );
        filesystem.unpause_events_and_flush();
    }

    #[gpui::test]
    fn lsp_query_snaps_an_inexact_column_to_the_nearest_symbol(cx: &mut TestAppContext) {
        let buffer = cx.new(|cx| Buffer::local("let value = compute(value);", cx));
        buffer.read_with(cx, |buffer, _| {
            let (anchor, note) =
                position(buffer, 1, Some(6), Some("value")).expect("column off by one");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 4));
            assert_eq!(
                note.as_deref(),
                Some(
                    "Used \"value\" at column 5, nearest to column 6. It also occurs at column 21 on line 1."
                )
            );
            let (anchor, _) =
                position(buffer, 1, Some(19), Some("value")).expect("column off by two");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 20));
        });
        let buffer = cx.new(|cx| Buffer::local("let long_name = long_name;", cx));
        buffer.read_with(cx, |buffer, _| {
            let (anchor, _) =
                position(buffer, 1, Some(12), Some("long_name")).expect("column inside symbol");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 4));
        });
    }

    #[gpui::test]
    fn lsp_query_uses_the_first_of_repeated_symbols_without_a_column(cx: &mut TestAppContext) {
        let buffer = cx.new(|cx| Buffer::local("λλ.value = value;", cx));
        buffer.read_with(cx, |buffer, _| {
            let (anchor, note) =
                position(buffer, 1, None, Some("value")).expect("first occurrence");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 5));
            assert_eq!(
                note.as_deref(),
                Some("Used \"value\" at column 4. It also occurs at column 12 on line 1.")
            );
        });
        let buffer = cx.new(|cx| Buffer::local("fn format_value(value: usize)", cx));
        buffer.read_with(cx, |buffer, _| {
            let (anchor, note) = position(buffer, 1, None, Some("value")).expect("whole word");
            assert_eq!(anchor.to_point(&buffer.snapshot()), Point::new(0, 16));
            assert_eq!(note, None);
        });
    }
}
