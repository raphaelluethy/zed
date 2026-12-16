use super::*;

impl CommandPaletteDelegate {
    /// Construct this delegate before the host moves focus. GPUI enumerates
    /// actions for the currently focused element, not an arbitrary handle.
    pub fn for_focused(
        workspace: WeakEntity<Workspace>,
        previous_focus_handle: FocusHandle,
        window: &Window,
        cx: &App,
    ) -> Self {
        debug_assert!(previous_focus_handle.contains_focused(window, cx));
        Self::new(
            WeakEntity::new_invalid(),
            workspace,
            CommandPalette::available_commands(window, cx),
            previous_focus_handle,
        )
    }

    pub fn is_updating_matches(&self) -> bool {
        self.updating_matches.is_some()
    }

    pub(super) fn usage_loader(
        &self,
        cx: &App,
    ) -> impl FnOnce() -> HashMap<SharedString, CommandUsage> + use<> {
        let db = CommandPaletteSettings::get_global(cx)
            .use_command_history
            .then(|| CommandPaletteDB::global(cx));
        // The standalone palette needs its eager first result. Detached hosts
        // can display other sources while the matching task reads history.
        let eager = self
            .command_palette
            .upgrade()
            .map(|_| Self::command_usage(db.as_ref()));
        move || eager.unwrap_or_else(|| Self::command_usage(db.as_ref()))
    }
}
