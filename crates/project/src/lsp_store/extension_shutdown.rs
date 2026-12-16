use super::LspStore;
use anyhow::Result;
use collections::HashSet;
use gpui::{AppContext as _, Context, Entity, Task};
use language::Buffer;
use lsp::LanguageServerSelector;

impl LspStore {
    pub fn shutdown_extension_servers_for_buffers(
        &mut self,
        buffers: Vec<Entity<Buffer>>,
        servers: HashSet<LanguageServerSelector>,
        forward_remote_stop: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if self.as_remote().is_some() {
            // A guest's disable would otherwise stop the host's server for everyone and pin it off.
            if !forward_remote_stop {
                return Task::ready(Ok(()));
            }
            return self.stop_language_servers_for_buffers(buffers, servers, cx);
        }

        let (_, shutdown) = self.stop_local_language_servers_for_buffers(&buffers, servers, cx);
        cx.background_spawn(async move {
            shutdown.await;
            Ok(())
        })
    }
}
