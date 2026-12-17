use super::*;

pub(super) fn setting() -> SettingsPageItem {
    SettingsPageItem::SettingItem(SettingItem {
        title: "Stash Before Discard",
        description: "Back up discarded files for Git Undo in local repositories. During a merge or rebase, you can discard files without conflicts. Resolve conflicts in selected files first.",
        field: Box::new(SettingField {
            organization_override: None,
            json_path: Some("git_panel.stash_before_discard"),
            pick: |content| content.git_panel.as_ref()?.stash_before_discard.as_ref(),
            write: |content, value, _| {
                content
                    .git_panel
                    .get_or_insert_default()
                    .stash_before_discard = value;
            },
        }),
        metadata: None,
        files: USER,
    })
}
