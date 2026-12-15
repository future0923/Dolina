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

pub(super) fn invalidate(cx: &mut App) {
    if cx.try_global::<Scan>().is_some() { cx.global_mut::<Scan>().seen = None; }
}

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

    fn draw(self, status: Status, index: usize, cx: &mut Context<Workspace>) -> AnyElement {
        let key = if self.mcp { "mcp" } else { "skill" };
        let control = if status == Status::Approved {
            let keyboard = self.receipt.clone();
            let clicked = self.receipt.clone();
            action(format!("project-{key}-disable-{index}"), None, "停用", false)
                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        revoke(&keyboard, window, cx);
                    }
                }))
                .on_click(cx.listener(move |_, _, window, cx| revoke(&clicked, window, cx)))
                .into_any_element()
        } else {
            let keyboard = self.clone();
            let clicked = self.clone();
            action(format!("project-{key}-review-{index}"), None, "审核并启用", false)
                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        open(FormKind::ProjectReview(keyboard.clone()), window, cx);
                    }
                }))
                .on_click(cx.listener(move |_, _, window, cx| open(FormKind::ProjectReview(clicked.clone()), window, cx)))
                .into_any_element()
        };
        let (badge, tint) = match status {
            Status::Pending => ("未审核 · 不生效", theme::ORANGE),
            Status::Changed => ("来源已变更 · 已暂停", theme::ORANGE),
            Status::Approved => ("已启用", theme::GREEN),
        };
        h_flex().id(format!("project-{key}-source-{index}")).test_support().px(px(12.)).py(px(10.))
            .gap(px(12.)).flex_wrap()
            .child(h_flex().size(px(32.)).flex_none().justify_center().rounded(px(8.))
                .bg(theme::alpha(theme::ACCENT, 0.12)).text_color(color(theme::ACCENT_TEXT))
                .child(Icon::new(if self.mcp { IconName::Server } else { IconName::WandSparkles }).size(px(16.))))
            .child(v_flex().min_w_0().flex_1().gap(px(4.))
                .child(h_flex().flex_wrap().gap(px(6.)).text_size(px(13.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(self.receipt.name.clone()))
                    .child(h_flex().px(px(5.)).gap(px(4.)).rounded(px(5.)).bg(color(theme::HOVER))
                        .text_color(color(theme::MUTED)).child(Icon::new(IconName::Folder).size(px(12.))).child(self.project.clone()))
                    .child(div().px(px(5.)).rounded(px(5.)).bg(theme::alpha(tint, 0.10)).text_color(color(tint)).child(badge)))
                .child(div().max_w_full().truncate().text_size(px(12.)).text_color(color(theme::MUTED))
                    .child(format!("{} · {}", self.path(), self.detail))))
            .child(control)
            .into_any_element()
    }
}

fn revoke(receipt: &Review, window: &mut Window, cx: &mut Context<Workspace>) {
    match project_sources::revoke(&root(), receipt) {
        Ok(()) => {
            window.push_notification("已停用，只影响此项目", cx);
            cx.refresh_windows();
        }
        Err(error) => window.push_notification(error, cx),
    }
    cx.notify();
}

pub(super) fn render(workspace: &Workspace, state: &Library, mcp: bool, cx: &mut Context<Workspace>) -> AnyElement {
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
    let scanning = scan.pending;
    let mut rows = Vec::new();
    let mut errors = Vec::new();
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
        errors.extend(found.errors.iter().filter(|(path, _)| (path.file_name().is_some_and(|name| name == ".mcp.json")) == mcp)
            .map(|(path, error)| format!("{} · {}：{error}", project, path.file_name().unwrap_or_default().to_string_lossy())));
    }
    let count = rows.len();
    let mut content = rows.into_iter().enumerate().map(|(index, item)| {
        let status = project_sources::status(state, &item.receipt);
        item.draw(status, index, cx)
    }).collect::<Vec<_>>();
    content.extend(errors.into_iter().map(|error| paragraph(error).px(px(12.)).py(px(9.)).text_color(color(theme::ORANGE)).into_any_element()));
    if content.is_empty() {
        content.push(empty(if scanning { "正在读取项目来源…" } else { "没有找到项目来源。" }));
    }
    v_flex().id(if mcp { "project-mcp-sources" } else { "project-skill-sources" }).test_support()
        .child(section("项目里的", Some(count), "只在所属项目生效"))
        .child(list(content)).into_any_element()
}
