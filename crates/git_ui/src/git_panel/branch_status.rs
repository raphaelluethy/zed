use super::*;
use workspace::{HideStatusItem, ItemHandle, StatusItemView};

struct BranchStatus {
    panel: WeakEntity<GitPanel>,
    workspace_focus: FocusHandle,
    menu: PopoverMenuHandle<ContextMenu>,
}

pub(super) fn register(workspace: &Workspace, window: &mut Window, cx: &mut Context<GitPanel>) {
    let panel = cx.weak_entity();
    if let Some(item) = workspace
        .status_bar()
        .read(cx)
        .item_of_type::<BranchStatus>()
    {
        item.update(cx, |item, cx| {
            item.panel = panel;
            cx.notify();
        });
        return;
    }
    let item = cx.new(|cx| BranchStatus {
        panel,
        workspace_focus: workspace.focus_handle(cx),
        menu: PopoverMenuHandle::default(),
    });
    workspace
        .status_bar()
        .update(cx, |bar, cx| bar.add_left_item(item, window, cx));
}

impl StatusItemView for BranchStatus {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

impl Render for BranchStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(panel) = self.panel.upgrade() else {
            return Empty.into_any_element();
        };
        let panel = panel.read(cx);
        let Some(repository) = &panel.active_repository else {
            return Empty.into_any_element();
        };
        let Some(branch) = &repository.read(cx).branch else {
            return Empty.into_any_element();
        };
        if panel.project.read(cx).active_repository(cx).as_ref() != Some(repository) {
            return Empty.into_any_element();
        }
        h_flex()
            .gap_1()
            .debug_selector(|| format!("git-status-branch-{}", branch.name()))
            .child(
                Icon::new(IconName::GitBranch)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div().max_w(rems(12.)).overflow_hidden().child(
                    Label::new(branch.name().to_owned())
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .when(
                panel.can_push_and_pull(cx) && panel.has_write_access(cx),
                |this| {
                    this.child(div().debug_selector(|| "git-status-sync".into()).child(
                        render_remote_button(
                            "status-sync",
                            branch,
                            self.workspace_focus.clone(),
                            None,
                            panel.pending_remote_operation,
                            self.menu.clone(),
                        ),
                    ))
                },
            )
            .into_any_element()
    }
}
