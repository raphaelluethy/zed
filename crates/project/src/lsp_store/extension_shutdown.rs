use super::LspStore;
use anyhow::Result;
use collections::HashSet;
use gpui::{AppContext as _, Context, Entity, Task};
use language::Buffer;
use lsp::LanguageServerSelector;

impl LspStore {
    pub fn shutdown_local_language_servers_for_buffers(
        &mut self,
        buffers: Vec<Entity<Buffer>>,
        servers: HashSet<LanguageServerSelector>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        // Only the host owns the adapter. Sending Stop over RPC would persist a user override.
        let (_, shutdown) = self.stop_local_language_servers_for_buffers(&buffers, servers, cx);
        cx.background_spawn(async move {
            shutdown.await;
            Ok(())
        })
    }
}
