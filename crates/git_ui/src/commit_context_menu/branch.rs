use super::*;
use crate::branch_context_menu::GitMenu;
use project::git_store::fork_undo::RecordedOperation;

pub(super) fn add_entries(
    menu: ContextMenu,
    repository: Option<&WeakEntity<Repository>>,
    workspace: &WeakEntity<Workspace>,
    sha: Oid,
    cx: &App,
) -> ContextMenu {
    menu.when_some(
        GitMenu::new(repository, workspace, sha, cx),
        |menu, actions| {
            menu.separator()
                .item(actions.branch_from_here())
                .item(actions.recorded_entry(
                    "Check Out Commit (Detached)",
                    RecordedOperation::CheckoutDetached(sha.to_string()),
                    None,
                ))
                .map(|menu| super::operations::add_entries(menu, &actions))
        },
    )
}
