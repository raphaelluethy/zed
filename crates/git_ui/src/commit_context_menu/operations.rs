use crate::branch_context_menu::GitMenu;
use git::repository::RestoreMode;
use project::git_store::fork_undo::RecordedOperation;
use ui::ContextMenu;

pub(super) fn add_entries(menu: ContextMenu, actions: &GitMenu) -> ContextMenu {
    let branch = actions
        .current
        .as_ref()
        .map_or("HEAD", |branch| branch.name());
    let commit = actions.sha.to_string();
    let short = actions.sha.display_short();
    let mut menu = menu
        .separator()
        .item(actions.recorded_entry(
            format!("Cherry-Pick into {branch}"),
            RecordedOperation::CherryPick(vec![commit.clone()]),
            None,
        ))
        .item(actions.recorded_entry(
            format!("Revert on {branch}"),
            RecordedOperation::Revert(vec![commit.clone()]),
            None,
        ))
        .item(actions.recorded_entry(
            format!("Rebase {branch} onto This Commit"),
            RecordedOperation::Rebase(commit.clone()),
            None,
        ))
        .item(actions.interactive_rebase());
    for (label, mode) in [
        ("Soft", RestoreMode::Soft),
        ("Mixed", RestoreMode::Mixed),
        ("Hard", RestoreMode::Hard),
    ] {
        let confirmation = (mode == RestoreMode::Hard).then(|| (
            "Hard Reset",
            format!("Reset {branch} to {short}? Undo can restore the branch tip, but not uncommitted changes discarded by a hard reset."),
        ));
        let suffix = if confirmation.is_some() { "…" } else { "" };
        menu = menu.item(actions.recorded_entry(
            format!("{label} Reset {branch}{suffix}"),
            RecordedOperation::Reset {
                commit: commit.clone(),
                mode,
            },
            confirmation,
        ));
    }
    menu.item(actions.recorded_entry(
        format!("Drop Commit from {branch}…"),
        RecordedOperation::DropCommit(actions.sha),
        Some((
            "Drop Commit",
            format!("Drop {short} from {branch}? This rewrites the history of {branch} by replaying later commits."),
        )),
    ))
}
