use super::Session;
use dap::{DapRegistry, OutputEvent, adapters::DebugAdapter};
use extension::{Event, ExtensionEvents};
use gpui::{Context, Entity, Subscription};
use worktree::Worktree;

pub(super) fn observe(
    adapter: &dyn DebugAdapter,
    worktree: &Entity<Worktree>,
    cx: &mut Context<Session>,
) -> Option<Subscription> {
    let extension_id = adapter.extension_id()?;
    if !worktree.read(cx).is_local() {
        return None;
    }
    let events = ExtensionEvents::try_global(cx)?;
    Some(cx.subscribe(&events, move |session, _, event, cx| {
        // Upgrades briefly unregister the adapter. Check for a provider only after reload finishes.
        if !matches!(event, Event::ExtensionsInstalledChanged) {
            return;
        }
        let provider = cx
            .try_global::<DapRegistry>()
            .and_then(|registry| registry.adapter(&session.adapter.0))
            .and_then(|adapter| adapter.extension_id());
        if provider.is_some() {
            return;
        }
        session.push_output(OutputEvent {
            category: None,
            output: format!(
                "Debugging stopped because the {extension_id} extension no longer provides the {} adapter.\n",
                session.adapter.0
            ),
            group: None,
            variables_reference: None,
            source: None,
            line: None,
            column: None,
            data: None,
            location_reference: None,
        });
        session.clear_active_debug_line(cx);
        session.shutdown(cx).detach();
    }))
}

#[cfg(any(test, feature = "test-support"))]
mod test_support {
    use super::Session;
    use crate::debugger::session::RunningMode;
    use dap::client::DebugAdapterClient;
    use futures::channel::oneshot;
    use gpui::{App, AsyncApp, Global};
    use std::sync::Arc;

    struct BootGate {
        started: oneshot::Sender<Arc<DebugAdapterClient>>,
        resume: oneshot::Receiver<()>,
    }
    impl Global for BootGate {}

    impl Session {
        pub fn pause_next_boot(
            cx: &mut App,
        ) -> (
            oneshot::Receiver<Arc<DebugAdapterClient>>,
            oneshot::Sender<()>,
        ) {
            let (started, client) = oneshot::channel();
            let (release, resume) = oneshot::channel();
            cx.set_global(BootGate { started, resume });
            (client, release)
        }
    }

    impl RunningMode {
        pub(in crate::debugger::session) async fn wait_for_boot_gate(
            &self,
            cx: &mut AsyncApp,
        ) -> anyhow::Result<()> {
            if cx.has_global::<BootGate>() {
                let gate = cx.update(|cx| cx.remove_global::<BootGate>());
                gate.started
                    .send(self.client.clone())
                    .map_err(|_| anyhow::anyhow!("boot observer dropped"))?;
                gate.resume.await?;
            }
            Ok(())
        }
    }
}
