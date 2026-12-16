use crate::{SettingField, SettingItem, SettingsPageItem, USER};

pub(super) fn section() -> [SettingsPageItem; 4] {
    [
        SettingsPageItem::SectionHeader("Pull Request Panel"),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Pull Request Panel Button",
            description: "Show the Pull Requests button in the status bar.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("pull_request_panel.button"),
                pick: |content| content.pull_request_panel.as_ref()?.button.as_ref(),
                write: |content, value, _| {
                    content.pull_request_panel.get_or_insert_default().button = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Pull Request Panel Dock",
            description: "Where to dock the Pull Request Panel.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("pull_request_panel.dock"),
                pick: |content| content.pull_request_panel.as_ref()?.dock.as_ref(),
                write: |content, value, _| {
                    content.pull_request_panel.get_or_insert_default().dock = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Pull Request Panel Default Width",
            description: "Default width of the Pull Request Panel in pixels.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("pull_request_panel.default_width"),
                pick: |content| content.pull_request_panel.as_ref()?.default_width.as_ref(),
                write: |content, value, _| {
                    content
                        .pull_request_panel
                        .get_or_insert_default()
                        .default_width = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
    ]
}
