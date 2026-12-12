use super::ThreadView;
use crate::agent_panel::AgentPanel;
use dynamic_ui::graph::GraphHost;
use gpui::{App, Entity, EntityId, WeakEntity, Window};
use workspace::{
    Workspace,
    dock::{Panel, PanelEvent},
};

pub(super) use dynamic_ui::graph::render;
pub(super) type CodeGraph = dynamic_ui::graph::CodeGraph<ThreadView>;

impl GraphHost for ThreadView {
    fn graph_workspace(&self) -> WeakEntity<Workspace> {
        self.workspace.clone()
    }

    fn last_graph(&self) -> Option<&Entity<CodeGraph>> {
        self.last_code_graph.as_ref()
    }

    fn remember_graph(&mut self, graph: Entity<CodeGraph>) {
        self.last_code_graph = Some(graph);
    }

    fn reveal_editor(workspace: &Workspace, window: &Window, cx: &mut App) -> Option<EntityId> {
        let panel = workspace.panel::<AgentPanel>(cx)?;
        if panel.read(cx).is_zoomed(window, cx) {
            panel.update(cx, |_, cx| cx.emit(PanelEvent::ZoomOut));
        }
        panel.read(cx).workspace_item().map(|item| item.item_id())
    }
}
