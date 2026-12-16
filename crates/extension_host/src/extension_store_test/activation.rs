use super::*;
use crate::ExtensionSettings;
use settings::Settings;

#[gpui::test]
fn auto_update_overrides_apply_in_both_directions(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| assert!(ExtensionSettings::get_global(cx).should_auto_update("ordinary")));

    for default in [false, true] {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.extension.extension_auto_update = Some(default);
                settings
                    .extension
                    .auto_update_extensions
                    .extend([(Arc::from("pinned"), false), (Arc::from("opt-in"), true)]);
                settings
                    .extension
                    .disabled_extensions
                    .insert("ordinary".into(), true);
            });
        });
        cx.update(|cx| {
            let settings = ExtensionSettings::get_global(cx);
            assert_eq!(settings.should_auto_update("ordinary"), default);
            assert!(!settings.should_auto_update("pinned"));
            assert!(settings.should_auto_update("opt-in"));
        });
    }
}
