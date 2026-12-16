use zed_extension_api as zed;

struct Probe;

zed::register_extension!(Probe);

impl zed::Extension for Probe {
    fn new() -> Self {
        #[cfg(not(feature = "v2"))]
        use wit::lathe::extension::commands;
        #[cfg(feature = "v2")]
        use wit::lathe::extension0_1_0::commands;

        #[cfg(not(feature = "v2"))]
        assert!(wit::lathe::extension::ui::set_status_text(None, None).is_err());
        assert!(
            commands::register_command(&commands::CommandSpec {
                id: "read".into(),
                title: " Read Buffer ".into(),
            })
            .is_ok()
        );
        Self
    }

    #[cfg(feature = "v2")]
    fn suggest_docs_packages(&self, provider: String) -> zed::Result<Vec<String>> {
        use wit::lathe::{
            extension0_1_0::extension_settings,
            extension0_2_0::{language_servers, workspace},
        };

        match provider.as_str() {
            "manage" => {
                workspace::create_folder("test")?;
            }
            "execute" => {
                language_servers::execute_command("test", "test", "[]")?;
            }
            _ => {
                extension_settings::get()?;
            }
        }
        Ok(Vec::new())
    }
}

#[cfg_attr(target_arch = "wasm32", unsafe(link_section = "lathe:api-version"))]
pub static VERSION: [u8; 6] = [0, 0, 0, if cfg!(feature = "v2") { 2 } else { 1 }, 0, 0];

#[cfg(not(feature = "v2"))]
wit::export!(Probe with_types_in wit);

#[cfg(not(feature = "v2"))]
mod wit {
    wit_bindgen::generate!({
        path: "../../crates/lathe_extension_host/wit/deps/lathe-extension-0.1.0",
    });

    impl exports::lathe::extension::command_handler::Guest for super::Probe {
        fn run_command(id: String) -> Result<(), String> {
            match id.as_str() {
                "read" => lathe::extension::buffers::active_buffer().map(drop),
                "late" => lathe::extension::commands::register_command(
                    &lathe::extension::commands::CommandSpec {
                        id: "late".into(),
                        title: "Late".into(),
                    },
                ),
                "settings" => lathe::extension::extension_settings::get().map(drop),
                _ => Ok(()),
            }
        }
    }

    impl exports::lathe::extension::event_handler::Guest for super::Probe {
        fn on_buffer_event(_: lathe::extension::events::BufferEvent) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(feature = "v2")]
mod wit {
    #[cfg(not(feature = "extension-only"))]
    wit_bindgen::generate!({
        path: "../../crates/lathe_extension_host/wit",
        world: "guest",
        generate_all,
        stubs,
    });

    #[cfg(feature = "extension-only")]
    wit_bindgen::generate!({
        path: "../../crates/lathe_extension_host/wit",
        world: "extension",
        generate_all,
        stubs,
    });
}
