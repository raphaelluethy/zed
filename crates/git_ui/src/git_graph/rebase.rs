use super::*;
use crate::interactive_rebase::{self, Mode};

#[derive(Clone)]
struct RebaseDrag {
    graph: WeakEntity<GitGraph>,
    repository: RepositoryId,
    sha: Oid,
    decoration: Option<SharedString>,
    offset: Point<Pixels>,
}

impl Render for RebaseDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source = self.decoration.as_deref().unwrap_or("current branch");
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(12.))
            .child(
                h_flex()
                    .elevation_2(cx)
                    .px_2()
                    .py_1()
                    .child(Label::new(format!("Rebase {source} onto…"))),
            )
    }
}

impl GitGraph {
    pub(super) fn squash_entry(&self, cx: &App) -> Option<Box<ContextMenuEntry>> {
        if self.marked_commits.len() < 2 {
            return None;
        }
        let repository = self.get_repository(cx)?;
        let entry = ContextMenuEntry::new("Squash Selected Commits…");
        if !repository.read(cx).git_store()?.read(cx).is_local() {
            return Some(Box::new(GitMenu::disabled_remote_entry(entry)));
        }
        let graph = repository
            .read(cx)
            .get_graph_data(self.log_source.clone(), self.log_order)?;
        let indices = self
            .marked_commits
            .iter()
            .filter_map(|sha| graph.commit_oid_to_index.get(sha));
        let oldest = if self.log_order == LogOrder::ReverseChronological {
            indices.min()?
        } else {
            indices.max()?
        };
        let parent = graph.commit_data.get(*oldest)?.parents.first().copied();
        let selected = self.marked_commits.clone();
        let workspace = self.workspace.clone();
        Some(Box::new(entry.handler(move |window, cx| {
            let load = match parent {
                Some(parent) => repository.read(cx).rebase_plan(parent.to_string(), cx),
                None => Task::ready(Err(anyhow::anyhow!("Cannot squash the root commit."))),
            };
            interactive_rebase::open(
                &workspace,
                &repository,
                load,
                Mode::Squash(selected.clone()),
                window,
                cx,
            );
        })))
    }

    pub(super) fn rebase_target(
        &self,
        graph: WeakEntity<Self>,
        element: Stateful<Div>,
        index: Option<usize>,
        decoration: Option<SharedString>,
        cx: &App,
    ) -> Stateful<Div> {
        // The graph and refs columns each share one hitbox across all visible rows.
        let element = element.when_some(index.filter(|_| decoration.is_none()), |row, index| {
            row.debug_selector(move || format!("rebase-target-{index}"))
        });
        if !self.git_store.read(cx).is_local() {
            return element;
        }
        let source = index
            .or(self.hovered_entry_idx)
            .and_then(|row| self.graph_data.commits.get(row));
        let element = element.when_some(source, |element, commit| {
            let drag = RebaseDrag {
                graph: graph.clone(),
                repository: self.repo_id,
                sha: commit.data.sha,
                decoration,
                offset: Point::default(),
            };
            element.on_drag(drag, |drag, offset, _, cx| {
                cx.new(|_| RebaseDrag {
                    offset,
                    ..drag.clone()
                })
            })
        });
        if !cx.has_active_drag() {
            return element;
        }
        element
            .when(index.is_some(), |element| {
                element.drag_over::<RebaseDrag>(|style, _, _, cx| {
                    style.bg(cx.theme().colors().drop_target_background)
                })
            })
            .on_drop(move |source: &RebaseDrag, window, cx| {
                cx.stop_propagation();
                let Some(handle) = graph.upgrade() else {
                    return;
                };
                if source.graph != graph || handle.read(cx).repo_id != source.repository {
                    return;
                }
                let index = index.or_else(|| {
                    handle.update(cx, |this, cx| {
                        this.row_at_position(window.mouse_position().y, window, cx)
                    })
                });
                let this = handle.read(cx);
                let Some(target) = index
                    .and_then(|index| this.graph_data.commits.get(index))
                    .map(|commit| commit.data.sha)
                    .filter(|target| *target != source.sha)
                else {
                    return;
                };
                let Some(repository) = this.get_repository(cx) else {
                    return;
                };
                let workspace = this.workspace.clone();
                let load = if let Some(name) = &source.decoration {
                    let name = name.strip_prefix("HEAD -> ").unwrap_or(name);
                    let branch =
                        GitMenu::new(Some(&repository.downgrade()), &workspace, source.sha, cx)
                            .and_then(|menu| {
                                menu.branch_for_ref(name)
                                    .filter(|branch| !branch.is_remote())
                                    .map(|branch| branch.ref_name.to_string())
                            });
                    match branch {
                        Some(branch) if !name.starts_with("tag: ") => repository
                            .read(cx)
                            .graph_rebase_plan(target, source.sha, Some(branch), cx),
                        _ => Task::ready(Err(anyhow::anyhow!(
                            "Drag a local branch or a commit on the current branch."
                        ))),
                    }
                } else {
                    repository
                        .read(cx)
                        .graph_rebase_plan(target, source.sha, None, cx)
                };
                interactive_rebase::open(&workspace, &repository, load, Mode::Preview, window, cx);
            })
    }
}
