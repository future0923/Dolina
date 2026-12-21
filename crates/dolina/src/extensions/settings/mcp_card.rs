//! Inline tool list for a managed service. Never connect just to render settings.
use super::*;
use crate::extensions::Mcp;
use std::{
    cell::RefCell,
};

type Catalog = Result<Vec<bridge::ToolSummary>>;

// Hand an explicit dialog check to the matching card on its next render.
// These are never session delivery records.
#[derive(Default)]
pub(crate) struct McpChecks(RefCell<Vec<(Mcp, PathBuf, Catalog)>>);

impl McpChecks {
    pub(super) fn from_form(next: &FormKind, window: &mut Window, cx: &mut App) {
        if let FormKind::McpTools(server, tools) = next {
            let cwd = match &server.scope {
                Scope::Project { root } => root.clone(),
                Scope::All => root(),
            };
            Self::publish(server.clone(), cwd, Ok(tools.clone()), window, cx);
        }
    }
    pub(super) fn clear(&self) {
        self.0.borrow_mut().clear();
    }
    pub(super) fn publish(
        server: Mcp,
        project: PathBuf,
        tools: Catalog,
        window: &mut Window,
        cx: &mut App,
    ) {
        Workspace::with_global(window, cx, move |w, _, cx| {
            let checks = w.mcp_checks.0.get_mut();
            checks.retain(|(m, _, _)| m.name != server.name);
            checks.push((server, project, tools));
            cx.notify();
        });
    }
}

pub(super) fn project(workspace: &Workspace, cx: &App) -> PathBuf {
    workspace
        .plugin_project(cx)
        .or_else(|| {
            workspace
                .focused_session(cx)
                .map(|s| crate::extensions::canonical(s.read(cx).project()))
        })
        .unwrap_or_else(root)
}

pub(super) fn plugin_off(library: &Library, m: &Mcp) -> bool {
    m.owner.as_ref().is_some_and(|owner| {
        !library
            .plugins
            .iter()
            .any(|p| p.id == *owner && p.on && !crate::plugins::desktop::quarantined(p))
    })
}
