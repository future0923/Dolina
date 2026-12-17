use super::cli::{self, Check, Platform, Update};
use super::*;
use crate::host::AgentRuntime;
use gpui_kit::{Animation, AnimationExt as _, AppContext as _, Div, SharedString, base::SelectableText};
use std::{cell::Cell, rc::Rc, time::Duration};

#[derive(Default)]
pub(crate) struct AgentPage {
    platform: Option<Platform>,
    folded: bool,
    fold_at: Option<Instant>,
    height: Rc<Cell<f32>>,
    copied: Option<(usize, Instant)>,
    checking: bool,
    checked: Option<Instant>,
    checks: Vec<(AgentKind, Check)>,
    queue: Vec<AgentKind>,
    total: usize,
    results: Vec<(AgentKind, Result<(), String>)>,
}

impl AgentPage {
    fn updates(&self) -> impl Iterator<Item = &Update> {
        self.checks.iter().filter_map(|(_, status)| match status {
            Check::Available(update) => Some(update),
            _ => None,
        })
    }

    // Other platforms are previews only. Never retain an override across visits.
    pub(crate) fn enter(&mut self) {
        self.platform = None;
        self.copied = None;
    }
}

impl Workspace {
    pub(crate) fn check_cli_updates(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let host = cx.global::<AgentHost>();
        let page = &mut self.agent_page;
        if host.checking || host.checked_at.is_none() || page.checking || !page.queue.is_empty() {
            return;
        }
        if !force && page.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(1800)) {
            return;
        }
        let installed = AgentKind::BUILTIN
            .into_iter()
            .filter_map(|a| {
                let runtime = host.get(a);
                Some((a, runtime.binary.clone()?, runtime.version.clone()?))
            })
            .collect::<Vec<_>>();
        page.checking = true;
        page.checks.clear();
        page.results.clear();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let checks = cx
                .background_spawn(async move {
                    std::thread::scope(|scope| {
                        let jobs = installed
                            .into_iter()
                            .map(|(a, b, v)| (a, scope.spawn(move || Update::check(a, &b, &v))))
                            .collect::<Vec<_>>();
                        jobs.into_iter().map(|(a, job)| (a, job.join().unwrap_or(Check::Failed))).collect()
                    })
                })
                .await;
            this.update_in(cx, |this, _, cx| {
                let page = &mut this.agent_page;
                page.checks = checks;
                page.checking = false;
                page.checked = Some(Instant::now());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn update_cli(&mut self, only: Option<AgentKind>, window: &mut Window, cx: &mut Context<Self>) {
        let page = &mut self.agent_page;
        if cx.global::<AgentHost>().checking || page.checking || !page.queue.is_empty() {
            return;
        }
        let jobs = page.updates().filter(|u| only.is_none_or(|a| a == u.agent)).cloned().collect::<Vec<_>>();
        if jobs.is_empty() {
            return;
        }
        page.queue = jobs.iter().map(|u| u.agent).collect();
        page.total = jobs.len();
        page.results.retain(|(a, _)| !page.queue.contains(a));
        cx.notify();
        // A single worker owns the queue: concurrent global package installs can collide.
        cx.spawn_in(window, async move |this, cx| {
            for job in jobs {
                let agent = job.agent;
                let (result, runtime) = cx
                    .background_spawn(async move {
                        let outcome = job.run();
                        let runtime = AgentRuntime::probe(agent);
                        (outcome, runtime)
                    })
                    .await;
                if this
                    .update_in(cx, |this, _, cx| {
                        let page = &mut this.agent_page;
                        page.queue.remove(0);
                        if result.is_ok() {
                            page.checks.retain(|(a, _)| *a != agent);
                        }
                        page.results.push((agent, result));
                        cx.global_mut::<AgentHost>().replace(agent, runtime);
                        this.refresh_agent_sessions(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }
}

fn name(agent: AgentKind) -> &'static str {
    if agent == AgentKind::Pi { "Pi" } else { agent.setup().name }
}
fn identity(agent: AgentKind) -> Div {
    let path = match agent {
        AgentKind::Pi => Some(("agents/pi.svg", false)),
        AgentKind::Codex => Some(("agents/codex.svg", true)),
        AgentKind::OpenCode => Some(("agents/opencode.svg", false)),
        AgentKind::Claude => Some(("agents/claude.svg", true)),
        AgentKind::Gemini => Some(("agents/gemini.svg", true)),
        AgentKind::Plugin(p) if p.setup.cli == "kimi" || p.setup.name == "Kimi CLI" => Some(("agents/kimi.svg", false)),
        _ => None,
    };
    let mark = match path {
        Some((path, true)) => gpui_kit::img(path).size(px(21.)).flex_none().into_any_element(),
        Some((path, false)) => {
            gpui_kit::svg().path(path).size(px(21.)).flex_none().text_color(color(theme::TEXT)).into_any_element()
        }
        None => agents::mark(agent.setup(), 21.).into_any_element(),
    };
    h_flex()
        .gap(px(12.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color(theme::TEXT))
        .child(mark)
        .child(div().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(name(agent)))
}
fn block(rows: Vec<AnyElement>) -> Div {
    list(rows).when(!theme::is_dark(), |d| d.bg(color(theme::MAIN)).border_color(color(theme::LINE)))
}
fn heading_row(label: &'static str, count: usize) -> Div {
    h_flex()
        .gap(px(7.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color(theme::TEXT_2))
        .child(label)
        .child(note(count.to_string()))
}
fn bar() -> Div {
    h_flex().min_h(px(28.)).mx(px(1.)).mt(px(24.)).mb(px(10.)).gap(px(9.)).flex_wrap()
}
fn note(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.5)).font_weight(FontWeight::NORMAL).text_color(color(theme::MUTED)).child(text.into())
}
fn spin(id: &'static str, busy: bool, cx: &gpui_kit::App) -> AnyElement {
    let icon = Icon::new(Lucide::RefreshCw).size(px(14.));
    if busy && !cx.reduce_motion() {
        icon.with_animation(id, Animation::new(Duration::from_secs(1)).repeat(), |icon, t| {
            icon.rotate(gpui_kit::radians(t * std::f32::consts::TAU))
        })
        .into_any_element()
    } else {
        icon.into_any_element()
    }
}
pub(super) fn render(page: &AgentPage, width: f32, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let host = cx.global::<AgentHost>();
    let checking = host.checking || page.checking;
    let busy = !page.queue.is_empty();
    let installed = AgentKind::all().into_iter().filter(|a| host.get(*a).binary.is_some()).collect::<Vec<_>>();
    let available =
        AgentKind::BUILTIN.into_iter().filter(|a| host.get(*a).status == AgentStatus::Missing).collect::<Vec<_>>();
    let automatic = page.updates().count();
    let manual = page.checks.iter().any(|(_, c)| matches!(c, Check::PiDownload(_)));
    let summary = if checking {
        "正在检测…".to_owned()
    } else if let Some(agent) = page.queue.first() {
        if page.total > 1 {
            format!("正在更新 {} · 已处理 {}/{}", name(*agent), page.total - page.queue.len(), page.total)
        } else {
            format!("正在更新 {}", name(*agent))
        }
    } else if manual && automatic > 0 {
        format!("{automatic} 个可直接更新 · 1 个需下载")
    } else if automatic > 0 {
        format!("{automatic} 个有新版本")
    } else if manual {
        "1 个需下载".into()
    } else if !page.results.is_empty() {
        "更新完成".into()
    } else {
        String::new()
    };
    let rows = installed.iter().map(|a| installed_row(*a, page, width, cx)).collect();
    let refresh = Button::new("agents-recheck")
        .ghost()
        .h(px(28.))
        .px(px(10.))
        .rounded(px(7.))
        .disabled(checking || busy)
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .accessibility_label("重新检测")
        .child(h_flex().gap(px(6.)).child(spin("cli-scan", checking, cx)).child("重新检测"))
        .on_click(cx.listener(|this, _, window, cx| this.probe_agents(window, cx)));
    v_flex()
        .w_full()
        .id("agents-page")
        .test_support()
        .child(
            h_flex()
                .justify_between()
                .child(div().text_size(px(22.)).line_height(px(29.)).font_weight(FontWeight::SEMIBOLD).child("智能体"))
                .child(refresh),
        )
        .child(
            bar()
                .child(heading_row("已安装", installed.len()))
                .child(div().flex_1())
                .when(busy && page.total > 1, |bar| {
                    bar.child(
                        track().child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(color(theme::ACCENT))
                                .w(relative((page.total - page.queue.len()) as f32 / page.total as f32)),
                        ),
                    )
                })
                .child(note(summary))
                .when(automatic > 1 && !busy, |bar| {
                    bar.child(
                        Button::new("agents-update-all")
                            .outline()
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(7.))
                            .text_size(px(12.))
                            .disabled(checking)
                            .accessibility_label("全部更新")
                            .child(
                                h_flex().gap(px(6.)).child(Icon::new(Lucide::Download).size(px(14.))).child("全部更新"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.update_cli(None, window, cx))),
                    )
                }),
        )
        .when(!installed.is_empty(), |d| d.child(block(rows)))
        .when(installed.is_empty() && !checking, |d| d.child(note("还没有安装智能体。")))
        .when(!available.is_empty(), |d| d.child(installs(&available, page, width, window, cx)))
        .into_any_element()
}
fn track() -> Div {
    div().relative().flex_none().w(px(88.)).h(px(4.)).rounded_full().overflow_hidden().bg(alpha(theme::MUTED, 0.23))
}

// Package managers do not expose a common byte count. Animate only the active
// row; the batch meter above counts jobs that have actually finished.
fn activity(cx: &gpui_kit::App) -> Div {
    let fill = div().absolute().h_full().w(relative(0.38)).rounded_full().bg(color(theme::ACCENT));
    if cx.reduce_motion() {
        track().child(fill.left(relative(0.31)))
    } else {
        track().child(fill.with_animation(
            "cli-progress",
            Animation::new(Duration::from_millis(1400)).repeat(),
            |bar, t| bar.left(relative(0.31 * (1. - (std::f32::consts::TAU * t).cos()))),
        ))
    }
}

fn installed_row(agent: AgentKind, page: &AgentPage, width: f32, cx: &mut Context<Workspace>) -> AnyElement {
    let host = cx.global::<AgentHost>();
    let runtime = host.get(agent);
    let enabled = host.enabled(agent);
    let default = host.default_agent() == Some(agent);
    let usable = host.usable(agent);
    let update = page.updates().find(|u| u.agent == agent);
    let result = page.results.iter().find(|(a, _)| *a == agent).map(|(_, r)| r);
    let mut info = h_flex()
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .gap_x(px(if width <= 420. { 6. } else { 12. }))
        .gap_y(px(7.))
        .child(identity(agent).when(width >= 490., |d| d.w(px(146.))))
        .when_some(runtime.version.clone(), |d, v| {
            d.child(
                div()
                    .when(width >= 490., |v| v.min_w(px(76.)))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.5))
                    .text_color(color(theme::MUTED))
                    .child(SelectableText::new(("agent-version", agent.index()), v)),
            )
        });
    if page.queue.first() == Some(&agent) {
        info =
            info.child(h_flex().gap(px(5.)).text_color(color(theme::MUTED)).child(activity(cx)).child(note("更新中…")));
    } else if page.queue.contains(&agent) {
        info = info.child(note("等待更新"));
    } else {
        if let Some(Err(error)) = result {
            info = info.child(note(error.clone()).text_color(color(theme::ACCENT_TEXT)));
        } else if runtime.status == AgentStatus::Outdated {
            let minimum = if agent == AgentKind::Gemini { agent_acp::GEMINI_MIN_VERSION } else { "2.0" };
            info = info.child(note(format!("需要 {minimum} 或更高版本")).text_color(color(theme::ACCENT_TEXT)));
        }
        if let Some(update) = update {
            let retry = matches!(result, Some(Err(_)));
            let label = if retry { "重试".to_string() } else { format!("更新到 {}", update.target) };
            let disabled = page.checking || host.checking || !page.queue.is_empty();
            info = info.child(
                h_flex()
                    .id(("cli-update", agent.index()))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(format!("{} {label}", name(agent)))
                    .px(px(9.))
                    .py(px(3.))
                    .gap(px(5.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(theme::ACCENT_TEXT))
                    .border_1()
                    .border_color(alpha(theme::ACCENT, 0.18))
                    .bg(alpha(theme::ACCENT, 0.08))
                    .when(disabled, |b| b.opacity(0.55))
                    .when(!disabled, |b| {
                        b.tab_index(0)
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::ACCENT, 0.16)))
                            .focus_visible(|s| s.border_color(color(theme::ACCENT)))
                            .on_click(cx.listener(move |this, _, window, cx| this.update_cli(Some(agent), window, cx)))
                    })
                    .child(Icon::new(if retry { Lucide::RefreshCw } else { Lucide::Download }).size(px(12.)))
                    .child(label),
            );
        } else if result.is_some_and(Result::is_ok) {
            info = info.child(
                h_flex()
                    .gap(px(5.))
                    .text_color(color(theme::GREEN))
                    .text_size(px(12.5))
                    .child(Icon::new(Lucide::Check).size(px(14.)))
                    .child("已更新"),
            );
        } else if host.checking || page.checking {
            if AgentKind::BUILTIN.contains(&agent) {
                info = info.child(note("检测中…"));
            }
        } else if let Some((_, check)) = page.checks.iter().find(|(a, _)| *a == agent) {
            info = match check {
                Check::PiDownload(target) => info.child(
                    Button::new("pi-download")
                        .outline()
                        .h(px(25.))
                        .px(px(9.))
                        .rounded(px(7.))
                        .text_size(px(12.))
                        .text_color(color(theme::ACCENT_TEXT))
                        .accessibility_label("打开 Pi 官方下载页")
                        .child(
                            h_flex()
                                .gap(px(5.))
                                .child(Icon::new(Lucide::ExternalLink).size(px(12.)))
                                .child(format!("下载 {target}")),
                        )
                        .on_click(|_, _, cx| cx.open_url(cli::PI_DOWNLOAD)),
                ),
                Check::Current => info.child(note("已是最新")),
                Check::Failed => info.child(note("版本检测失败").text_color(color(theme::ACCENT_TEXT))),
                Check::External => info.child(note("由外部管理")),
                Check::Available(_) => info,
            };
        }
    }
    if host.status(agent) == AgentStatus::NeedsLogin {
        info = info.child(note("需要登录").text_color(color(theme::ACCENT_TEXT)));
        if let Some(fix) = AgentFix::for_runtime(agent, runtime) {
            info = info.child(fix_action(&fix));
        }
    }
    if runtime.status == AgentStatus::NeedsCheck && !host.checking && !page.checking && !page.queue.contains(&agent) {
        info = info.child(note(runtime.probe_issue.unwrap_or("智能体检测异常退出")).text_color(color(theme::ACCENT_TEXT)));
    }
    if !enabled {
        info = info.child(note("已停用"));
    }
    let toggle = if enabled { "停用" } else { "启用" };
    let more = Button::new(("agent-more", agent.index()))
        .ghost()
        .size(px(28.))
        .p_0()
        .rounded(px(7.))
        .accessibility_label(format!("{} 的更多操作", name(agent)))
        .when(width > 420., |b| {
            b.opacity(0.).group_hover("cli-row", |s| s.opacity(1.)).focus_visible(|s| s.opacity(1.))
        })
        .icon(Icon::new(Lucide::Ellipsis).size(px(16.)))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            menu.min_w(px(180.))
                .item(PopupMenuItem::new("新对话默认使用").checked(default).disabled(!usable).on_click(
                    move |_, window, cx| {
                        Workspace::with_global(window, cx, move |this, window, cx| {
                            let result = cx.global_mut::<AgentHost>().set_default(agent);
                            if result.is_ok() {
                                window.push_notification(format!("新对话默认使用 {}", name(agent)), cx);
                            }
                            this.update_agents(result, window, cx);
                        })
                    },
                ))
                .item(PopupMenuItem::new(toggle).on_click(move |_, window, cx| {
                    Workspace::with_global(window, cx, move |this, window, cx| {
                        let host = cx.global::<AgentHost>();
                        if host.usable(agent) && !AgentKind::all().into_iter().any(|a| a != agent && host.usable(a)) {
                            window.push_notification("至少保留一个可用的智能体", cx);
                            return;
                        }
                        let result = cx.global_mut::<AgentHost>().set_enabled(agent, !enabled);
                        if result.is_ok() {
                            window.push_notification(
                                if enabled {
                                    format!("已停用 {}，仍可查看已有对话", name(agent))
                                } else {
                                    format!("已启用 {}", name(agent))
                                },
                                cx,
                            );
                        }
                        this.update_agents(result, window, cx);
                    })
                }))
        });
    h_flex()
        .group("cli-row")
        .id(("installed-agent", agent.index()))
        .test_support()
        .w_full()
        .min_h(px(55.))
        .py(px(11.))
        .px(px(if width <= 420. { 10. } else { 16. }))
        .gap(px(12.))
        .hover(|s| s.bg(alpha(theme::HOVER, 0.42)))
        .child(info)
        .child(more)
        .into_any_element()
}

fn installs(
    available: &[AgentKind],
    page: &AgentPage,
    width: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let os = page.platform.unwrap_or_else(Platform::host);
    let open = !page.folded;
    let elapsed = page.fold_at.filter(|_| !cx.reduce_motion()).map_or(1., |t| t.elapsed().as_secs_f32());
    if elapsed < 0.2 {
        window.request_animation_frame();
    }
    let progress = |duration: f32, curve| {
        let t = crate::timeline::ease((elapsed / duration).min(1.), curve);
        if open { t } else { 1. - t }
    };
    let height = progress(0.2, [0.2, 0.8, 0.2, 1.]);
    let turn = progress(0.18, [0.2, 0.8, 0.2, 1.]);
    let alpha = progress(0.16, [0.25, 0.1, 0.25, 1.]);
    let fold = h_flex()
        .id("cli-fold")
        .test_support()
        .role(Role::Button)
        .aria_label("安装其他智能体")
        .tab_index(0)
        .py(px(4.))
        .gap(px(7.))
        .rounded(px(5.))
        .cursor_pointer()
        .text_color(color(theme::MUTED))
        .hover(|s| s.text_color(color(theme::TEXT)))
        .focus_visible(|s| s.bg(color(theme::HOVER)))
        .child(heading_row("安装其他智能体", available.len()))
        .child(
            Icon::new(Lucide::ChevronRight).size(px(14.)).rotate(gpui_kit::radians(turn * std::f32::consts::FRAC_PI_2)),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.agent_page.folded = !this.agent_page.folded;
            this.agent_page.fold_at = Some(Instant::now());
            cx.notify();
        }));
    let platform = Button::new("cli-platform")
        .ghost()
        .h(px(28.))
        .px(px(10.))
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .accessibility_label(format!("安装命令适用系统，{}", os.label()))
        .child(h_flex().gap(px(6.)).child(os.label()).child(Icon::new(Lucide::ChevronDown).size(px(14.))))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = menu.min_w(px(180.));
            for p in Platform::ALL {
                menu = menu.item(PopupMenuItem::new(p.label()).checked(p == os).on_click(move |_, window, cx| {
                    Workspace::with_global(window, cx, move |this, _, cx| {
                        this.agent_page.platform = Some(p);
                        this.agent_page.copied = None;
                        cx.notify();
                    })
                }));
            }
            menu
        });
    let head = bar().child(fold).child(div().flex_1()).when(open, |h| h.child(platform));
    let panel = v_flex().w_full().child(head);
    if height <= 0. {
        return panel;
    }
    let terminal = if os == Platform::Windows { " PowerShell " } else { "终端" };
    let rows = available.iter().map(|agent| install_row(*agent, os, page, width, cx)).collect();
    let body = v_flex()
        .w_full()
        .flex_none()
        .opacity(alpha)
        .child(
            note(format!("复制一条命令，在{terminal}里运行。安装完成后，点「重新检测」。"))
                .line_height(px(20.))
                .mb(px(13.)),
        )
        .child(block(rows));
    let measured = page.height.clone();
    panel.child(
        div()
            .w_full()
            .overflow_hidden()
            .when(height < 1., |d| d.h(px(measured.get() * height)))
            .on_children_prepainted(move |children, _, _| {
                if let Some(child) = children.first() {
                    measured.set(f32::from(child.size.height));
                }
            })
            .child(body),
    )
}
fn install_row(
    agent: AgentKind,
    os: Platform,
    page: &AgentPage,
    width: f32,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let tight = width <= 420.;
    let stacked = width <= 650.;
    let ways = cli::commands(agent, os).into_iter().enumerate().map(|(i, (via, cmd))| {
        let key = agent.index() * 10 + i;
        let copied = page.copied.is_some_and(|(id, _)| id == key);
        let copy = icon_button(("cli-copy", key), if copied { Lucide::Check } else { Lucide::Copy }, 24.)
            .test_support()
            .role(Role::Button)
            .aria_label(format!("复制 {} 的 {via} 安装命令", name(agent)))
            .tab_index(0)
            .focus_visible(|s| s.bg(color(theme::HOVER)).text_color(color(theme::ACCENT_TEXT)))
            .when(copied, |b| b.text_color(color(theme::GREEN)))
            .on_click(cx.listener({
                let cmd = cmd.clone();
                move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd.clone()));
                    let stamp = Some((key, Instant::now()));
                    this.agent_page.copied = stamp;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(1600)).await;
                        this.update(cx, |this, cx| {
                            if this.agent_page.copied == stamp {
                                this.agent_page.copied = None;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }));
        let field = h_flex()
            .min_w_0()
            .when(!tight, |d| d.flex_1())
            .when(tight, |d| d.w_full())
            .bg(color(theme::FIELD))
            .border_1()
            .border_color(color(theme::LINE_SOFT))
            .rounded(px(7.))
            .gap(px(4.))
            .pl(px(10.))
            .pr(px(3.))
            .py(px(2.))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_size(px(12.))
                    .line_height(px(19.2))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(color(theme::TEXT_2))
                    .child(SelectableText::new(("cli-cmd", key), cmd)),
            )
            .child(copy);
        (if tight { v_flex() } else { h_flex() })
            .w_full()
            .gap(px(if tight { 3. } else { 8. }))
            .child(note(via).text_size(px(12.)).when(!tight, |d| d.flex_none().w(px(if stacked { 72. } else { 80. }))))
            .child(field)
    });
    (if stacked { v_flex() } else { h_flex() })
        .w_full()
        .px(px(if tight { 10. } else { 16. }))
        .py(px(15.))
        .gap(px(if tight { 6. } else { 12. }))
        .hover(|s| s.bg(alpha(theme::HOVER, 0.42)))
        .child(identity(agent).when(!stacked, |d| d.w(px(146.)).flex_none()))
        .child(
            v_flex()
                .min_w_0()
                .gap(px(if tight { 12. } else { 8. }))
                .when(!stacked, |d| d.flex_1())
                .when(stacked, |d| d.w_full())
                .children(ways),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn return_to_device_after_previewing_other_platforms() {
        let mut page = AgentPage::default();
        let host = Platform::host();
        assert_eq!(
            host.label(),
            if cfg!(windows) {
                "Windows"
            } else if cfg!(target_os = "macos") {
                "macOS"
            } else {
                "Linux"
            }
        );
        for os in Platform::ALL {
            page.platform = Some(os);
            page.copied = Some((0, Instant::now()));
            page.enter();
            assert_eq!(page.platform.unwrap_or_else(Platform::host), host);
            assert!(page.copied.is_none());
        }
    }
}
