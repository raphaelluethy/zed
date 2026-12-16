use crate::{
    Capability, Slot,
    bindings::{
        v1::lathe::extension::{buffers, commands, events, extension_settings, tasks, ui},
        v2::lathe::extension0_2_0::{
            agents, decorations, diagnostics, language_servers, surfaces, views, workspace,
        },
    },
};

const UNAVAILABLE: &str = "not available yet";
const UNSUPPORTED: &str = "unsupported";

fn unavailable<T>(slot: &Slot, capability: Capability) -> Result<T, String> {
    slot.as_ref()
        .ok_or("permission denied")?
        .require(capability)?;
    Err(UNAVAILABLE.into())
}

impl events::Host for Slot {}

impl commands::Host for Slot {
    async fn register_command(&mut self, _: commands::CommandSpec) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}

impl buffers::Host for Slot {
    async fn active_buffer(&mut self) -> Result<Option<buffers::BufferSnapshot>, String> {
        unavailable(self, Capability::BufferRead)
    }

    async fn edit_active_buffer(
        &mut self,
        _: u64,
        _: Vec<buffers::BufferEdit>,
    ) -> Result<(), String> {
        unavailable(self, Capability::BufferWrite)
    }

    async fn select_in_active_buffer(
        &mut self,
        _: u64,
        _: Vec<buffers::ByteRange>,
    ) -> Result<(), String> {
        unavailable(self, Capability::BufferWrite)
    }
}

impl ui::Host for Slot {
    async fn set_status_text(
        &mut self,
        _: Option<String>,
        _: Option<String>,
    ) -> Result<(), String> {
        unavailable(self, Capability::UiStatus)
    }

    async fn show_notification(
        &mut self,
        _: ui::NotificationLevel,
        _: String,
    ) -> Result<(), String> {
        unavailable(self, Capability::UiStatus)
    }

    async fn prompt_input(
        &mut self,
        _: String,
        _: Option<String>,
    ) -> Result<Option<String>, String> {
        unavailable(self, Capability::UiPrompt)
    }

    async fn quick_pick(
        &mut self,
        _: String,
        _: Vec<ui::PickItem>,
    ) -> Result<Option<String>, String> {
        unavailable(self, Capability::UiPrompt)
    }
}

impl tasks::Host for Slot {
    async fn spawn_task(&mut self, _: tasks::TaskSpec) -> Result<(), String> {
        unavailable(self, Capability::TasksSpawn)
    }
}

impl extension_settings::Host for Slot {
    async fn get(&mut self) -> Result<Option<String>, String> {
        Err(UNAVAILABLE.into())
    }
}

impl views::Host for Slot {
    async fn open_location(&mut self, _: views::Location) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }

    async fn update_view(&mut self, _: String, _: views::View) -> Result<(), String> {
        unavailable(self, Capability::UiViews)
    }

    async fn remove_view(&mut self, _: String) -> Result<(), String> {
        unavailable(self, Capability::UiViews)
    }
}

impl surfaces::Host for Slot {
    async fn register_panel(&mut self, _: surfaces::PanelSpec) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }

    async fn register_preview(&mut self, _: surfaces::PreviewSpec) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }

    async fn set_status_item(&mut self, _: Option<surfaces::StatusItem>) -> Result<(), String> {
        unavailable(self, Capability::UiStatus)
    }

    async fn window_folders(&mut self) -> Result<Vec<String>, String> {
        unavailable(self, Capability::UiViews)
    }
}

impl decorations::Host for Slot {
    async fn set_decorations(
        &mut self,
        _: u64,
        _: String,
        _: Vec<decorations::Decoration>,
    ) -> Result<(), String> {
        unavailable(self, Capability::UiDecorations)
    }
}

impl diagnostics::Host for Slot {
    async fn list_diagnostics(
        &mut self,
        _: Vec<String>,
    ) -> Result<Vec<diagnostics::FileDiagnostics>, String> {
        unavailable(self, Capability::DiagnosticsRead)
    }

    async fn listen_for_changes(&mut self) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}

impl language_servers::Host for Slot {
    async fn execute_command(&mut self, _: String, _: String, _: String) -> Result<u32, String> {
        Err(UNSUPPORTED.into())
    }
}

impl agents::Host for Slot {
    async fn start_thread(&mut self, _: String, _: String) -> Result<(), String> {
        unavailable(self, Capability::AgentThreads)
    }
}

impl workspace::Host for Slot {
    async fn read_file(&mut self, _: String) -> Result<workspace::FileContent, String> {
        unavailable(self, Capability::WorkspaceRead)
    }

    async fn find_files(
        &mut self,
        _: String,
        _: u32,
    ) -> Result<Vec<workspace::FileLocation>, String> {
        unavailable(self, Capability::WorkspaceRead)
    }

    async fn search_text(
        &mut self,
        _: String,
        _: workspace::SearchOptions,
        _: u32,
    ) -> Result<workspace::SearchResults, String> {
        unavailable(self, Capability::WorkspaceRead)
    }

    async fn apply_edit(&mut self, _: Vec<workspace::FileEdit>, _: bool) -> Result<(), String> {
        unavailable(self, Capability::WorkspaceWrite)
    }

    async fn create_file(
        &mut self,
        _: String,
        _: String,
        _: bool,
    ) -> Result<workspace::FileLocation, String> {
        Err(UNSUPPORTED.into())
    }

    async fn create_folder(&mut self, _: String) -> Result<workspace::FileLocation, String> {
        Err(UNSUPPORTED.into())
    }

    async fn copy_file(
        &mut self,
        _: String,
        _: String,
        _: bool,
    ) -> Result<workspace::FileLocation, String> {
        Err(UNSUPPORTED.into())
    }

    async fn rename_path(
        &mut self,
        _: String,
        _: String,
        _: bool,
    ) -> Result<workspace::FileLocation, String> {
        Err(UNSUPPORTED.into())
    }

    async fn delete_path(&mut self, _: String, _: workspace::DeleteMode) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }

    async fn watch_files(&mut self, _: Vec<String>) -> Result<(), String> {
        unavailable(self, Capability::WorkspaceRead)
    }
}
