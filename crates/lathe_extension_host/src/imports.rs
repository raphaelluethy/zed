use futures::channel::oneshot;

use crate::{
    Capability, Reply, Request, Slot,
    bindings::{
        v1::lathe::extension::{buffers, commands, events, extension_settings, tasks, ui},
        v2::lathe::extension0_2_0::{
            agents, decorations, diagnostics, language_servers, surfaces, views, workspace,
        },
    },
};

const UNAVAILABLE: &str = "not available yet";
const UNSUPPORTED: &str = "unsupported";

fn unavailable<T>(slot: &mut Slot, capability: Capability) -> Result<T, String> {
    slot.as_mut()
        .ok_or("permission denied")?
        .require(capability)?;
    Err(UNAVAILABLE.into())
}

impl events::Host for Slot {}

impl commands::Host for Slot {
    async fn register_command(&mut self, spec: commands::CommandSpec) -> Result<(), String> {
        let commands = self
            .as_mut()
            .and_then(|state| state.commands.as_mut())
            .ok_or("register commands during initialization")?;
        if !(1..=64).contains(&spec.id.len())
            || !spec
                .id
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        {
            return Err(
                "command IDs must be 1–64 lowercase ASCII letters, digits or hyphens".into(),
            );
        }
        let title = spec.title.trim();
        if title.is_empty() || title.contains(char::is_control) {
            return Err("expected a nonempty, single-line command title".into());
        }
        if commands.contains_key(spec.id.as_str()) {
            return Err(format!("duplicate command ID: {}", spec.id));
        }
        commands.insert(spec.id.into(), title.into());
        Ok(())
    }
}

async fn request<T>(
    slot: &mut Slot,
    capability: Capability,
    build: impl FnOnce(Reply<T>) -> Request,
) -> Result<T, String> {
    let state = slot.as_mut().ok_or("permission denied")?;
    state.require(capability)?;
    let (reply, result) = oneshot::channel();
    state
        .requests
        .as_ref()
        .ok_or("no workspace")?
        .unbounded_send(build(reply))
        .map_err(|_| "workspace closed")?;
    result
        .await
        .map_err(|_| "request cancelled")?
        .map_err(|error| error.to_string())
}

impl buffers::Host for Slot {
    async fn active_buffer(&mut self) -> Result<Option<buffers::BufferSnapshot>, String> {
        request(self, Capability::BufferRead, Request::Read).await
    }

    async fn edit_active_buffer(
        &mut self,
        version: u64,
        edits: Vec<buffers::BufferEdit>,
    ) -> Result<(), String> {
        request(self, Capability::BufferWrite, |reply| {
            Request::Edit(version, edits, reply)
        })
        .await
    }

    async fn select_in_active_buffer(
        &mut self,
        version: u64,
        ranges: Vec<buffers::ByteRange>,
    ) -> Result<(), String> {
        request(self, Capability::BufferWrite, |reply| {
            Request::Select(version, ranges, reply)
        })
        .await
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

#[test]
fn imports_without_grants() -> anyhow::Result<()> {
    use crate::{ApiVersion, Grants, HookHandle, State};
    use agents::Host as _;
    use buffers::Host as _;
    use commands::Host as _;
    use decorations::Host as _;
    use diagnostics::Host as _;
    use extension_settings::Host as _;
    use language_servers::Host as _;
    use std::sync::Arc;
    use surfaces::Host as _;
    use tasks::Host as _;
    use ui::Host as _;
    use views::Host as _;
    use workspace::Host as _;

    #[track_caller]
    fn check<T>(result: Result<T, String>, expected: &str) {
        assert_eq!(result.err().as_deref(), Some(expected));
    }

    let hooks = HookHandle::default();
    assert!(hooks.set(Arc::new(Grants::default())).is_ok());
    let manifest = r#"
        lathe_capabilities = [
            "buffer:read", "buffer:write", "ui:status", "ui:prompt", "tasks:spawn",
            "ui:views", "ui:decorations", "diagnostics:read", "agent:threads",
            "workspace:read", "workspace:write", "workspace:manage"
        ]
    "#;
    let mut slot = Some(State::new(
        ApiVersion::V0_2,
        "test".into(),
        Some("test".into()),
        manifest,
        hooks,
    )?);
    pollster::block_on(async {
        check(slot.active_buffer().await, "permission denied: BufferRead");
        check(
            slot.edit_active_buffer(1, vec![]).await,
            "permission denied: BufferWrite",
        );
        check(
            slot.select_in_active_buffer(1, vec![]).await,
            "permission denied: BufferWrite",
        );
        check(
            slot.set_status_text(None, None).await,
            "permission denied: UiStatus",
        );
        check(
            slot.show_notification(ui::NotificationLevel::Info, "test".into())
                .await,
            "permission denied: UiStatus",
        );
        check(
            slot.prompt_input("test".into(), None).await,
            "permission denied: UiPrompt",
        );
        check(
            slot.quick_pick("test".into(), vec![]).await,
            "permission denied: UiPrompt",
        );
        let task = tasks::TaskSpec {
            label: "test".into(),
            command: "echo".into(),
            args: vec![],
            cwd: None,
            env: vec![],
            reveal: tasks::TaskReveal::Never,
        };
        check(slot.spawn_task(task).await, "permission denied: TasksSpawn");
        check(
            slot.update_view("test".into(), views::View { nodes: vec![] })
                .await,
            "permission denied: UiViews",
        );
        check(
            slot.remove_view("test".into()).await,
            "permission denied: UiViews",
        );
        check(
            slot.set_status_item(None).await,
            "permission denied: UiStatus",
        );
        check(slot.window_folders().await, "permission denied: UiViews");
        check(
            slot.set_decorations(1, "test".into(), vec![]).await,
            "permission denied: UiDecorations",
        );
        check(
            slot.list_diagnostics(vec![]).await,
            "permission denied: DiagnosticsRead",
        );
        check(
            slot.start_thread("test".into(), "test".into()).await,
            "permission denied: AgentThreads",
        );
        check(
            slot.read_file("a".into()).await,
            "permission denied: WorkspaceRead",
        );
        check(
            slot.find_files("*".into(), 1).await,
            "permission denied: WorkspaceRead",
        );
        let options = workspace::SearchOptions {
            regex: false,
            case_sensitive: false,
            whole_word: false,
            include_ignored: false,
            include_globs: vec![],
            exclude_globs: vec![],
        };
        check(
            slot.search_text("test".into(), options, 1).await,
            "permission denied: WorkspaceRead",
        );
        check(
            slot.watch_files(vec![]).await,
            "permission denied: WorkspaceRead",
        );
        check(
            slot.apply_edit(vec![], false).await,
            "permission denied: WorkspaceWrite",
        );

        check(
            slot.execute_command("server".into(), "test".into(), "[]".into())
                .await,
            "unsupported",
        );
        check(
            slot.create_file("a".into(), String::new(), false).await,
            "unsupported",
        );
        check(slot.create_folder("dir".into()).await, "unsupported");
        check(
            slot.copy_file("a".into(), "b".into(), false).await,
            "unsupported",
        );
        check(
            slot.rename_path("a".into(), "b".into(), false).await,
            "unsupported",
        );
        check(
            slot.delete_path("a".into(), workspace::DeleteMode::Trash)
                .await,
            "unsupported",
        );

        let command = |id: &str, title: &str| commands::CommandSpec {
            id: id.into(),
            title: title.into(),
        };
        assert_eq!(slot.register_command(command("test", "Test")).await, Ok(()));
        for (id, title) in [("test", "Other"), ("Invalid", "Test"), ("empty", " ")] {
            assert!(slot.register_command(command(id, title)).await.is_err());
        }
        check(slot.get().await, "not available yet");
        let location = views::Location {
            path: "a".into(),
            line: None,
            column: None,
        };
        check(slot.open_location(location).await, "not available yet");
        let panel = surfaces::PanelSpec {
            id: "test".into(),
            title: "Test".into(),
            icon: None,
            dock: surfaces::DockSide::Left,
        };
        check(slot.register_panel(panel).await, "not available yet");
        let preview = surfaces::PreviewSpec {
            id: "test".into(),
            title: "Test".into(),
            file_suffixes: vec![".txt".into()],
        };
        check(slot.register_preview(preview).await, "not available yet");
        check(slot.listen_for_changes().await, "not available yet");
    });
    Ok(())
}
