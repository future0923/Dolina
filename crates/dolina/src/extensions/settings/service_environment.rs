use super::plugin_page::meta;
use super::*;

use crate::extensions::{self, Plugin, ReadMcp};
use gpui_kit::component::spinner::Spinner;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Item {
    id: String,
    title: String,
    state: String,
    detail: String,
    fix: Option<String>,
    #[serde(rename = "fixIcon")]
    fix_icon: Option<String>,
}
impl Item {
    fn needs_attention(&self) -> bool {
        !matches!(self.state.as_str(), "ok" | "optional")
    }
}
#[derive(Deserialize)]
struct Repair {
    id: String,
    state: String,
    detail: String,
    progress: Option<f32>,
}
#[derive(Default, Deserialize)]
struct Snapshot {
    items: Vec<Item>,
    background: Option<bool>,
    repair: Option<Repair>,
}
pub(super) struct Environment {
    workspace: gpui_kit::WeakEntity<Workspace>,
    plugin: Plugin,
    project: PathBuf,
    snapshot: Snapshot,
    checked: Option<String>,
    pending: Option<(String, String)>,
    busy: bool,
    expanded: bool,
    error: Option<String>,
}
impl Environment {
    pub(super) fn badge(&self) -> (String, crate::model_settings::State) {
        use crate::model_settings::State;
        if self.snapshot.repair.as_ref().is_some_and(|r| matches!(r.state.as_str(), "running" | "cancelling")) {
            return ("正在修复环境".into(), State::Warn);
        }
        if self.error.is_some() {
            return ("环境检查失败".into(), State::Bad);
        }
        if self.checked.is_none() {
            return ("正在检查环境".into(), State::Off);
        }
        let count = self.snapshot.items.iter().filter(|i| i.needs_attention()).count();
        if count > 0 { (format!("{count} 项环境要处理"), State::Warn) }
        else { ("服务运行中".into(), State::Ok) }
    }
    fn refresh(&mut self, operation: Option<(String, String)>, cx: &mut Context<Self>) {
        if self.busy {
            if operation.is_some() {
                self.pending = operation;
            }
            return;
        }
        self.busy = true;
        self.error = None;
        let (plugin, project) = (self.plugin.clone(), self.project.clone());
        cx.spawn(async move |owner, cx| {
            let result = cx
                .background_spawn(async move {
                    let root = extensions::root();
                    let lib = Library::load(&root)?;
                    let plugin = lib
                        .plugins
                        .iter()
                        .find(|p| {
                            p.id == plugin.id
                                && p.dir == plugin.dir
                                && p.active(&project, &Default::default())
                        })
                        .ok_or("此项目没有启用该插件")?;
                    let source = plugin
                        .declarations
                        .environment()
                        .ok_or("插件没有声明环境检查")?;
                    let server = lib
                        .mcp
                        .iter()
                        .find(|s| {
                            s.owner.as_deref() == Some(&plugin.id)
                                && s.name == source.server
                                && s.on
                                && s.scope.includes(&project)
                                && !s.options.manual
                        })
                        .ok_or("插件服务已关闭")?
                        .clone();
                    if let Some((id, action)) = operation {
                        let (tool, args) = if id == "background" {
                            (
                                source.configure.as_deref(),
                                json!({"background":action=="on"}),
                            )
                        } else {
                            (source.repair.as_deref(), json!({"id":id,"action":action}))
                        };
                        extensions::service_action(
                            &root,
                            &project,
                            plugin,
                            server.clone(),
                            tool.ok_or("未声明此操作")?,
                            args,
                            &[],
                        )?;
                    }
                    let data = ReadMcp::open(&root, &project, server)?.call(
                        &source.server,
                        &source.check,
                        &json!({}),
                    )?;
                    serde_json::from_value::<Snapshot>(data).map_err(extensions::err)
                })
                .await;
            let poll = owner
                .update(cx, |p, cx| {
                    let previous = p.badge().0;
                    p.busy = false;
                    match result {
                        Ok(v) => {
                            p.checked = Some(chrono::Local::now().format("%H:%M").to_string());
                            p.snapshot = v;
                        }
                        Err(e) => p.error = Some(e),
                    };
                    if previous != p.badge().0 {
                        let _ = p.workspace.update(cx, |_, cx| cx.notify());
                    }
                    if let Some(action) = p.pending.take() {
                        p.refresh(Some(action), cx);
                        return false;
                    }
                    cx.notify();
                    p.error.is_none()
                        && p.snapshot
                            .repair
                            .as_ref()
                            .is_some_and(|j| matches!(j.state.as_str(), "running" | "cancelling"))
                })
                .unwrap_or(false);
            if poll {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let _ = owner.update(cx, |p, cx| p.refresh(None, cx));
            }
        })
        .detach();
        cx.notify();
    }
}
pub(super) fn panel(
    plugin: &Plugin,
    project: &Path,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<Environment> {
    let workspace = cx.entity().downgrade();
    let k = format!("tl-health-{}-{}", plugin.dir.display(), project.display());
    w.use_keyed_state(k, cx, |_, cx| {
        let mut p = Environment {
            workspace,
            plugin: plugin.clone(),
            project: project.into(),
            snapshot: Default::default(),
            checked: None,
            pending: None,
            busy: false,
            expanded: false,
            error: None,
        };
        p.refresh(None, cx);
        p
    })
}
impl Render for Environment {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let job = self.snapshot.repair.as_ref();
        let running = job.filter(|j| matches!(j.state.as_str(), "running" | "cancelling"));
        let status = if running.is_some() {
            "修复完成后自动重新检查".into()
        } else if let Some(t) = &self.checked {
            let count = self
                .snapshot
                .items
                .iter()
                .filter(|i| i.needs_attention())
                .count();
            format!(
                "{t} 检查 · {}",
                if count == 0 {
                    "全部通过".into()
                } else {
                    format!("{count} 项要处理")
                }
            )
        } else {
            "正在读取工具版本…".into()
        };
        let mut panel = v_flex()
            .w_full()
            .min_w_0()
            .pt(px(12.))
            .gap(px(10.))
            .border_t_1()
            .border_color(color(theme::LINE_SOFT))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        div().text_size(px(11.5)).text_color(color(theme::FAINT))
                            .child(super::plugin_page::disclosure(
                                "tl-health-toggle", "环境检查", "环境检查", self.expanded, cx,
                                |panel, cx| {
                                    panel.expanded = !panel.expanded;
                                    cx.notify();
                                },
                            )),
                    )
                    .child(meta(status))
                    .child(div().flex_1())
                    .child(
                        gpui_kit::component::button::Button::new("tl-health-refresh")
                            .outline()
                            .label("重新检查")
                            .icon(Icon::new(IconName::RefreshCw).size(px(13.)))
                            .on_click(cx.listener(|p, _, _, cx| p.refresh(None, cx))),
                    ),
            );
        if let Some(err) = &self.error {
            panel = panel.child(meta(err.clone()).text_color(color(theme::RED)));
        }
        let mut rows = v_flex()
            .rounded(px(12.))
            .border_1()
            .border_color(color(theme::LINE))
            .overflow_hidden();
        let visible = if self.expanded { self.snapshot.items.as_slice() } else { &[] };
        for (index, item) in visible.iter().enumerate() {
            let active = running.filter(|j| j.id == item.id);
            let tone = match item.state.as_str() {
                _ if active.is_some() => theme::ACCENT,
                "ok" => theme::GREEN,
                "optional" => theme::MUTED,
                "warning" => theme::ACCENT_TEXT,
                _ => theme::RED,
            };
            let icon = if active.is_some() {
                Spinner::new().into_any_element()
            } else {
                Icon::new(match item.state.as_str() {
                    "ok" => IconName::Check,
                    "optional" => IconName::Minus,
                    "warning" => IconName::TriangleAlert,
                    _ => IconName::X,
                })
                .size(px(15.))
                .text_color(color(tone))
                .into_any_element()
            };
            let mut body = v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(h_flex().flex_wrap().gap(px(8.)).text_size(px(14.)).child(item.title.clone())
                    .when(active.is_none() && matches!(item.state.as_str(), "warning" | "missing"), |row| {
                        let label = if item.state == "missing" { "缺少" } else { "建议处理" };
                        row.child(badge(label).bg(theme::alpha(tone, 0.10)).text_color(color(tone)))
                    }))
                .child(meta(active.map_or_else(||item.detail.clone(),|job|match job.progress {Some(p)=>format!("{} · {:.0}%",job.detail,p.clamp(0.,100.)),None=>job.detail.clone()})));
            if let Some(job) = active {
                body = body.child(div().w_full().max_w(px(320.)).child(
                    crate::workspace::plugin_surface::plugin_progress::Progress {
                        id: format!("plugin-repair-{}", item.id),
                        target: job.progress.map(|n| n.clamp(0., 100.) / 100.),
                        label: None,
                    },
                ));
            }
            if let Some(j) = job.filter(|j| j.id == item.id && j.state == "error") {
                body = body.child(meta(j.detail.clone()).text_color(color(theme::RED)));
            }
            let mut row = h_flex()
                .gap(px(12.))
                .px(px(16.))
                .py(px(12.))
                .when(index > 0, |r| {
                    r.border_t_1().border_color(color(theme::LINE_SOFT))
                })
                .child(
                    h_flex()
                        .size(px(34.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(9.))
                        .bg(theme::alpha(tone, if active.is_some() { 0.12 } else { 0.09 }))
                        .text_color(color(tone))
                        .child(icon),
                )
                .child(body);
            let op = if active.is_some_and(|j| j.state == "cancelling") {
                None
            } else if active.is_some() {
                Some(("取消", "cancel"))
            } else if running.is_none() {
                item.fix.as_deref().map(|f| (f, "start"))
            } else {
                None
            };
            if let Some((label, verb)) = op {
                let id = item.id.clone();
                row = row.child(
                    gpui_kit::component::button::Button::new(format!("tl-fix-{id}"))
                        .outline()
                        .label(label.to_owned())
                        .when(verb == "start", |b| match item.fix_icon.as_deref() {
                            Some("download") => b.icon(Icon::new(IconName::Download).size(px(13.))),
                            Some("wrench") => b.icon(Icon::new(IconName::Wrench).size(px(13.))),
                            _ => b,
                        })
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.refresh(Some((id.clone(), verb.into())), cx)
                        })),
                );
            }
            rows = rows.child(row);
        }
        panel.when(!visible.is_empty(), |panel| panel.child(rows)).when_some(
            self.snapshot.background.zip(self.plugin.declarations.environment().and_then(|e| e.background)),
            |panel, (on, explanation)| {
                let action = if on { "off" } else { "on" };
                panel.child(
                    h_flex()
                        .gap(px(8.))
                        .py(px(10.))
                        .child(meta("后台运行"))
                        .child(meta(explanation).flex_1())
                        .child(
                            h_flex()
                                .id("tl-background")
                                .role(Role::Switch)
                                .aria_label("后台运行")
                                .aria_selected(on)
                                .tab_index(0)
                                .rounded_full()
                                .cursor_pointer()
                                .border_1()
                                .border_color(gpui_kit::transparent_black())
                                .focus_visible(|s| s.border_color(color(theme::ACCENT)))
                                .child(crate::widgets::switch(on))
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    p.refresh(Some(("background".into(), action.into())), cx)
                                }))
                                .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| {
                                    if matches!(e.keystroke.key.as_str(), "space" | "enter") {
                                        cx.stop_propagation();
                                        p.refresh(Some(("background".into(), action.into())), cx)
                                    }
                                })),
                        ),
                )
            },
        )
    }
}
