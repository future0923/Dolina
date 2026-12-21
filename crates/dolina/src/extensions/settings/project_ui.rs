use std::time::{Duration, Instant};

use super::*;
use crate::extensions::project_sources::{self, Discovery, Review, Status};
use gpui_kit::Global;

#[derive(Default)]
struct Scan {
    inputs: Vec<(String, PathBuf)>,
    projects: Vec<(String, Discovery)>,
    seen: Option<Instant>,
    pending: bool,
}

impl Global for Scan {}

#[derive(Clone)]
pub(super) struct ReviewItem {
    pub receipt: Review,
    pub project: String,
    pub detail: String,
    pub mcp: bool,
    pub command: bool,
    pub scripts: usize,
}

impl ReviewItem {
    pub fn path(&self) -> String {
        self.receipt.source.strip_prefix(&self.receipt.project).unwrap_or(&self.receipt.source)
            .display().to_string()
    }
}

pub(super) fn revoke(receipt: &Review, window: &mut Window, cx: &mut Context<Workspace>) {
    match project_sources::revoke(&root(), receipt) {
        Ok(()) => {
            window.push_notification("已停用，只影响此项目", cx);
            cx.refresh_windows();
        }
        Err(error) => window.push_notification(error, cx),
    }
    cx.notify();
}

/// Skills or MCP services found in the user's projects, with their review state.
/// Scans in the background and redraws when done.
pub(super) fn items(workspace: &Workspace, state: &Library, mcp: bool, cx: &mut Context<Workspace>) -> Vec<(ReviewItem, Status)> {
    if cx.try_global::<Scan>().is_none() { cx.set_global(Scan::default()); }
    let projects = workspace.project_choices();
    let start = {
        let scan = cx.global_mut::<Scan>();
        if projects != scan.inputs {
            scan.inputs = projects.clone();
            scan.projects.clear();
            scan.seen = None;
        }
        !scan.pending && scan.seen.is_none_or(|seen| seen.elapsed() > Duration::from_secs(3))
    };
    if start && !projects.is_empty() {
        cx.global_mut::<Scan>().pending = true;
        cx.spawn(async move |this, cx| {
            let choices = projects.clone();
            let found = cx.background_spawn(async move {
                choices.into_iter().map(|(name, path)| {
                    let discovery = project_sources::discover(&path)
                        .unwrap_or_else(|error| Discovery { errors: vec![(path, error)], ..Default::default() });
                    (name, discovery)
                }).collect::<Vec<_>>()
            }).await;
            let _ = this.update(cx, |_, cx| {
                let scan = cx.global_mut::<Scan>();
                scan.pending = false;
                if scan.inputs == projects {
                    scan.seen = Some(Instant::now());
                    scan.projects = found;
                }
                cx.notify();
            });
            cx.background_executor().timer(Duration::from_millis(3200)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }).detach();
    }
    let scan = cx.global::<Scan>();
    let mut rows = Vec::new();
    for (project, found) in &scan.projects {
        if mcp {
            rows.extend(found.mcp.iter().map(|item| ReviewItem {
                receipt: item.review.clone(), project: project.clone(), detail: item.value.label(), mcp,
                command: matches!(item.value, Transport::Stdio { .. }),
                scripts: 0,
            }));
        } else {
            rows.extend(found.skills.iter().map(|item| ReviewItem {
                receipt: item.review.clone(), project: project.clone(), detail: item.value.description.clone(),
                mcp, command: false, scripts: item.scripts,
            }));
        }
    }
    rows.into_iter().map(|item| {
        let status = project_sources::status(state, &item.receipt);
        (item, status)
    }).collect()
}
