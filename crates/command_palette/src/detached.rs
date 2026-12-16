use super::*;

impl CommandPaletteDelegate {
    /// Build the picker while `previous_focus_handle` still has focus. GPUI
    /// enumerates actions for the current focus on the picker's first query.
    pub fn for_focused(
        workspace: WeakEntity<Workspace>,
        previous_focus_handle: FocusHandle,
    ) -> Self {
        Self::new(None, workspace, None, previous_focus_handle)
    }
}
