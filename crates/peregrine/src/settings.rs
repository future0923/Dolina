//! Settings follows the workspace's own rail and keeps the chat panes alive.

use std::time::Instant;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, Window,
    div, px, relative,
};

use crate::agents::{self, AgentKind, AgentSetup};
use crate::host::{AgentFix, AgentHost, AgentStatus};
use crate::pane::{mode_color_of, mode_icon};
use crate::theme::{self, Preference, alpha, color};
use crate::widgets::{icon_button, running_label, switch, window_drag_area};
use crate::workspace::{CloseSettings, Workspace};

pub(crate) const HEADING_DESCRIPTION_MAX_WIDTH: f32 = 640.;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SettingsTab {
    General,
    Agents,
    Models,
    Shortcuts,
    About,
    Plugins,
    Mcp,
    Skills,
    Knowledge,
    Memory,
    Computer,
    Instructions,
}

pub fn fade(since: Option<Instant>, window: &mut Window, cx: &gpui_kit::App) -> f32 {
    if cx.reduce_motion() { return 1.; }
    let t = since.map_or(1., |since| (since.elapsed().as_secs_f32() / 0.16).min(1.));
    if t < 1. {
        window.request_animation_frame();
    }
    t * (2. - t)
}

pub fn render(
    tab: SettingsTab,
    focus: &FocusHandle,
    available: f32,
    viewport: f32,
    entered: f32,
    models: Option<gpui_kit::Entity<crate::model_settings::ModelsPage>>,
    about: Option<AnyElement>,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let models_narrow = matches!(tab, SettingsTab::Models | SettingsTab::Instructions) && viewport < 720.;
    let nav_width = if models_narrow { 126. } else if available < 810. && !matches!(tab, SettingsTab::Memory | SettingsTab::Instructions) { 228. } else { 288. };
    let compact = available - nav_width < 670.;
    let nav = v_flex()
        .w(px(nav_width))
        .h_full()
        .flex_none()
        .bg(color(if tab == SettingsTab::Memory { theme::MEMORY_SIDEBAR } else { theme::SIDE }))
        .pl(px(4.))
        .pr(px(10.))
        .pb(px(14.))
        .gap(px(2.))
        .child(window_drag_area(
            div().id("settings-drag").w_full().h(px(46.)).flex_none(),
        ))
        .child(
            h_flex()
                .h(px(34.))
                .mb(px(10.))
                .px(px(10.))
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("设置"),
        )
        .children(
            [
                (
                    "常规",
                    Lucide::SlidersHorizontal,
                    Some(SettingsTab::General),
                ),
                ("智能体", Lucide::Bot, Some(SettingsTab::Agents)),
                ("模型", Lucide::Sparkles, Some(SettingsTab::Models)),
                ("系统指令", Lucide::MessageSquareText, Some(SettingsTab::Instructions)),
                ("插件", Lucide::Grid2x2, Some(SettingsTab::Plugins)),
                ("MCP 服务", Lucide::Server, Some(SettingsTab::Mcp)),
                ("技能", Lucide::WandSparkles, Some(SettingsTab::Skills)),
                ("知识库", Lucide::FileText, Some(SettingsTab::Knowledge)),
                ("记忆", Lucide::Brain, Some(SettingsTab::Memory)),
                ("快捷键", Lucide::Keyboard, Some(SettingsTab::Shortcuts)),
            ]
            .into_iter()
            .map(|(label, glyph, target)| {
                let current = target == Some(tab);
                nav_row(label, glyph, current).on_click(cx.listener(
                    move |workspace, _, window, cx| {
                        if let Some(target) = target {
                            workspace.show_settings(target, window, cx);
                        } else {
                            window.push_notification(format!("{label}设置还在做"), cx);
                        }
                    },
                ))
            }),
        )
        .child(div().flex_1())
        .child(
            nav_row("返回对话", Lucide::ChevronLeft, false)
                .when(!models_narrow, |row| row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(color(theme::FAINT))
                        .child("Esc"),
                ))
                .on_click(
                    cx.listener(|workspace, _, window, cx| workspace.close_settings(window, cx)),
                ),
        );

    let body = match tab {
        SettingsTab::Agents => agent_page(compact, cx),
        SettingsTab::General => general_page(cx),
        SettingsTab::Shortcuts => shortcuts_page(cx),
        SettingsTab::About => about.unwrap_or_else(|| div().into_any_element()),
        SettingsTab::Models => models.map_or_else(|| div().into_any_element(), |page| page.into_any_element()),
        SettingsTab::Instructions => workspace.instructions_page.clone().map_or_else(|| div().into_any_element(), |page| page.into_any_element()),
        _ => crate::plugins::settings_pages::render(tab, viewport, workspace, window, cx),
    };
    h_flex()
        .id("settings-page")
        .test_support()
        .key_context("PeregrineSettings")
        .track_focus(focus)
        .min_w_0()
        .flex_1()
        .h_full()
        .opacity(entered)
        .on_action(
            cx.listener(|this, _: &CloseSettings, window, cx| this.close_settings(window, cx)),
        )
        .child(nav)
        .child(
            div()
                .id((
                    "settings-scroll",
                    tab as u32,
                ))
                .h_full()
                .min_h_0()
                .flex_1()
                .min_w_0()
                .overflow_y_scroll()
                .track_scroll(&workspace.settings_scroll)
                .when(tab == SettingsTab::Memory && workspace.settings_scroll.max_offset().y > px(0.), |scroll| scroll.pr(px(10.)))
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(1040.))
                        .mx_auto()
                        .px(px(if models_narrow { 16. } else if compact && !matches!(tab, SettingsTab::Shortcuts | SettingsTab::Models | SettingsTab::Memory | SettingsTab::Instructions) { 24. } else { 40. }))
                        .pt(px(60.))
                        .pb(px(64.))
                        .child(body),
                ),
        )
        .into_any_element()
}

fn shortcuts_page(cx: &gpui_kit::App) -> AnyElement {
    let key = |mac, other| if cfg!(target_os = "macos") { mac } else { other };
    use crate::workspace::{CloseTab, NewChat, OpenOverview, OpenPalette, OpenProject, OpenSettings, SplitRight, ToggleReview, ToggleSidebar};
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let os = cx.platform_info().os;
    let mono = cx.theme().mono_font_family.clone();
    let display = |action: &dyn gpui_kit::Action| {
        keymap.bindings_for_action(action).map(|binding| binding.keystrokes().iter().map(|key| key.display(os).to_string())
            .collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" / ")
    };
    let groups = [
        ("工作区", vec![("搜索对话、正文和命令", display(&OpenPalette)), ("新对话", display(&NewChat)), ("打开项目", display(&OpenProject)),
            ("打开总览", display(&OpenOverview)), ("打开设置", display(&OpenSettings)), ("切换侧栏", display(&ToggleSidebar))]),
        ("标签与审查", vec![("关闭当前标签", display(&CloseTab)), ("向右拆分", display(&SplitRight)),
            ("切换审查面板", display(&ToggleReview)), ("切换到第 1–9 个标签", key("⌘1–9", "Ctrl+1–9").into())]),
        ("输入框", vec![("发送或加入队列", "↵".into()), ("换行", "⇧↵".into()),
            ("引导当前轮（Pi / Codex）", key("⌘↵", "Ctrl+↵").into()),
            ("粘贴文字或截图", display(&gpui_kit::component::input::Paste))]),
    ];
    let mut bindings = std::collections::BTreeMap::new();
    let mut conflicts = std::collections::BTreeSet::new();
    for binding in keymap.bindings() {
        let action = binding.action().name();
        if !action.starts_with("peregrine") { continue; }
        let context = binding.predicate().map_or(String::new(), |predicate| predicate.to_string());
        let shortcut = binding.keystrokes().iter().map(|key| key.display(os).to_string()).collect::<Vec<_>>().join(" ");
        let entry = (context, shortcut.clone());
        if bindings.insert(entry.clone(), action).is_some_and(|previous| previous != action) { conflicts.insert(shortcut); }
    }
    v_flex().id("shortcuts-page").test_support()
        .child(heading("快捷键", "查看当前可用的按键和生效范围。此页只读。"))
        .child(div().mb(px(14.)).text_size(px(13.)).line_height(px(18.)).text_color(color(theme::MUTED))
            .child("同一个键可以在不同位置有不同作用。例如输入框里的回车是发送；菜单没有主动选中操作时，回车不执行。只提示应用内同一范围的冲突，不显示无法检测的系统级占用。"))
        .when(!conflicts.is_empty(), |page| page.child(div().mt(px(8.)).text_size(px(12.)).text_color(color(theme::ACCENT_TEXT))
            .child(format!("同一范围内冲突：{}", conflicts.into_iter().collect::<Vec<_>>().join("、")))))
        .children(groups.into_iter().map(|(title, rows)| {
            let rows = rows.into_iter().map(|(label, shortcut)| h_flex().min_h(px(46.)).px(px(16.)).gap(px(14.))
                .text_size(px(14.)).child(div().flex_1().child(label))
                .child(div().font_family(mono.clone()).whitespace_nowrap().text_size(px(12.)).text_color(color(theme::TEXT_2))
                    .child(if shortcut.is_empty() { "未绑定".into() } else { shortcut }))
                .into_any_element()).collect();
            v_flex().child(group(title, None, "")).child(
                list(rows).when(!theme::is_dark(), |list| list.bg(color(theme::MAIN)).border_color(color(theme::LINE))),
            )
        }))
        .into_any_element()
}

fn nav_row(
    label: &'static str,
    glyph: Lucide,
    selected: bool,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(gpui_kit::SharedString::from(format!(
            "settings-nav-{label}"
        )))
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .focus_visible(|s| s.bg(color(theme::MENU_HOVER)))
        .h(px(34.))
        .px(px(10.))
        .rounded(px(9.))
        .gap(px(10.))
        .cursor_pointer()
        .when(selected, |r| r.bg(color(theme::RAISED_2)))
        .when(!selected, |r| r.hover(|s| s.bg(color(theme::HOVER))))
        .text_size(px(14.))
        .text_color(color(if selected { theme::TEXT } else { theme::TEXT_2 }))
        .child(
            Icon::new(glyph)
                .size(px(16.))
                .text_color(color(if selected { theme::TEXT_2 } else { theme::MUTED })),
        )
        .child(div().flex_1().child(label))
}

fn heading(title: &'static str, text: &'static str) -> gpui_kit::Div {
    v_flex()
        .min_w_0()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .max_w(px(HEADING_DESCRIPTION_MAX_WIDTH))
                .text_size(px(13.5))
                .line_height(relative(1.55))
                .text_color(color(theme::MUTED))
                .child(text),
        )
}

fn group(label: &'static str, n: Option<usize>, hint: &'static str) -> gpui_kit::Div {
    h_flex()
        .mt(px(28.))
        .mb(px(8.))
        .mx(px(2.))
        .gap(px(8.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .child(label)
        .when_some(n, |r, n| {
            r.child(div().text_color(color(theme::FAINT)).child(n.to_string()))
        })
        .child(div().flex_1())
        .when(!hint.is_empty(), |r| {
            r.child(div().text_color(color(theme::FAINT)).child(hint))
        })
}

fn list(rows: Vec<AnyElement>) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(color(theme::LINE_SOFT))
        .bg(color(theme::LANE))
        .children(rows.into_iter().enumerate().map(|(i, row)| {
            div()
                .when(i > 0, |r| {
                    r.border_t_1().border_color(color(theme::LINE_SOFT))
                })
                .child(row)
        }))
}

fn empty(label: &'static str) -> AnyElement {
    div()
        .py(px(14.))
        .px(px(16.))
        .text_size(px(13.))
        .line_height(relative(1.6))
        .text_color(color(theme::FAINT))
        .child(label)
        .into_any_element()
}

fn badge(label: &'static str, tone: theme::Tone) -> gpui_kit::Div {
    h_flex()
        .h(px(20.))
        .px(px(8.))
        .gap(px(5.))
        .rounded_full()
        .text_size(px(11.5))
        .text_color(color(tone))
        .bg(alpha(tone, 0.11))
        .child(div().size(px(6.)).rounded_full().bg(color(tone)))
        .child(label)
}

fn agent_page(compact: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let host = cx.global::<AgentHost>();
    let installed: Vec<_> = AgentKind::BUILTIN
        .into_iter()
        .filter(|a| host.get(*a).binary.is_some())
        .collect();
    let provided: Vec<_> = AgentKind::all().into_iter().filter(|a| a.is_plugin()).collect();
    let missing: Vec<_> = AgentKind::BUILTIN
        .into_iter()
        .filter(|a| host.get(*a).status == AgentStatus::Missing)
        .map(AgentKind::setup)
        .chain(
            host.candidates
                .iter()
                .filter(|(setup, path)| {
                    host.checked_at.is_some() && setup.install.is_some() && path.is_none()
                })
                .map(|(setup, _)| *setup),
        )
        .collect();
    let unsupported: Vec<_> = host
        .candidates
        .iter()
        .filter_map(|(setup, path)| {
            path.as_ref()
                .map(|path| (*setup, path.display().to_string()))
        })
        .collect();
    let checking = host.checking;
    let checked = host
        .checked_at
        .map(|at| {
            let seconds = at.elapsed().unwrap_or_default().as_secs();
            if seconds < 60 {
                "上次检测：刚刚".into()
            } else {
                format!("上次检测：{} 分钟前", seconds / 60)
            }
        })
        .unwrap_or_else(|| "尚未检测".into());
    let default = host.default_agent();
    let ready: Vec<_> = AgentKind::all()
        .into_iter()
        .filter(|a| host.usable(*a))
        .collect();

    let check = h_flex()
        .flex_none()
        .gap(px(10.))
        .text_size(px(12.))
        .text_color(color(theme::FAINT))
        .when(checking, |r| r.child(running_label("agents-checking-sweep", "正在检测…")))
        .when(!checking, |r| r.child(checked))
        .child(
            Button::new("agents-recheck")
                .label("重新检测")
                .icon(Icon::new(Lucide::RefreshCw))
                .outline()
                .h(px(28.))
                .text_size(px(12.))
                .disabled(checking)
                .on_click(cx.listener(|this, _, window, cx| this.probe_agents(window, cx))),
        );

    let installed_rows = if installed.is_empty() {
        vec![empty(if checking {
            "正在检测本机智能体…"
        } else {
            "没有找到已安装的受支持智能体。"
        })]
    } else {
        installed
            .iter()
            .map(|agent| installed_row(*agent, cx))
            .collect()
    };
    let provided_rows: Vec<_> = provided.iter().map(|agent| installed_row(*agent, cx)).collect();
    let missing_rows = if missing.is_empty() {
        vec![empty(if checking {
            "正在检查安装情况…"
        } else {
            "没有可安装项。"
        })]
    } else {
        missing
            .iter()
            .map(|setup| available_row(*setup, cx.theme().mono_font_family.clone()))
            .collect()
    };
    let unsupported_rows = if unsupported.is_empty() {
        vec![empty(
            "本机没找到其他编码 Agent。装了 Peregrine 还驱动不了的 Agent（比如 Cursor Agent、Goose），会列在这里。",
        )]
    } else {
        unsupported
            .iter()
            .map(|(setup, path)| {
                h_flex()
                    .items_start()
                    .w_full()
                    .gap(px(14.))
                    .px(px(16.))
                    .py(px(14.))
                    .child(agents::mark(*setup, 32.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .text_size(px(14.5))
                                    .child(setup.name)
                                    .child(badge("暂未支持", theme::MUTED)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(color(theme::MUTED))
                                    .child(path.clone()),
                            ),
                    )
                    .into_any_element()
            })
            .collect()
    };
    let default_picker = Button::new("default-agent")
        .outline()
        .h(px(30.))
        .text_size(px(13.))
        .disabled(ready.is_empty())
        .child(
            h_flex()
                .gap(px(7.))
                .when_some(default, |r, agent| {
                    r.child(agents::mark(agent.setup(), 16.))
                })
                .child(default.map_or("没有可用智能体", |a| a.setup().name))
                .child(Icon::new(Lucide::ChevronDown).size(px(13.))),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = menu.label("新对话默认用");
            for agent in ready.iter().copied() {
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        h_flex()
                            .gap(px(8.))
                            .child(agents::mark(agent.setup(), 16.))
                            .child(agent.setup().name)
                    })
                    .accessibility_label(agent.setup().name)
                    .checked(default == Some(agent))
                    .on_click(move |_, window, cx| {
                        Workspace::with_global(window, cx, move |this, window, cx| {
                            let result = cx.global_mut::<AgentHost>().set_default(agent);
                            this.update_agents(result, window, cx);
                        })
                    }),
                );
            }
            menu
        });

    v_flex()
        .w_full()
        .child(if compact {
            v_flex()
                .gap(px(12.))
                .child(heading(
                    "智能体",
                    "Peregrine 在本机用命令行驱动这些 Agent，登录和计费都走它们各自的账号。",
                ))
                .child(h_flex().justify_end().child(check))
                .into_any_element()
        } else {
            h_flex()
                .items_end()
                .gap(px(16.))
                .child(
                    heading(
                        "智能体",
                        "Peregrine 在本机用命令行驱动这些 Agent，登录和计费都走它们各自的账号。",
                    )
                    .flex_1(),
                )
                .child(check)
                .into_any_element()
        })
        .child(group("已安装", Some(installed.len()), ""))
        .child(list(installed_rows))
        .when(!provided_rows.is_empty(), |page| page
            .child(group("插件提供", Some(provided_rows.len()), "只用于单聊"))
            .child(list(provided_rows)))
        .child(group("可安装", Some(missing.len()), "装好后点「重新检测」"))
        .child(list(missing_rows))
        .child(group("暂未支持", Some(unsupported.len()), ""))
        .child(list(unsupported_rows))
        .child(group("新对话与并发", None, ""))
        .child(list(vec![
            setting_row(
                "新对话默认用",
                "发第一条消息前可以在输入框左下角换",
                default_picker.into_any_element(),
            ),
            setting_row(
                "同时运行的对话",
                "超出时新消息排队，按发送顺序开始",
                stepper(true, cx.global::<AgentHost>().concurrency().total, cx),
            ),
            setting_row(
                "每个 Agent 最多",
                "避免同一个账号并发太多被限流",
                stepper(false, cx.global::<AgentHost>().concurrency().per_agent, cx),
            ),
        ]))
        .into_any_element()
}

fn installed_row(agent: AgentKind, cx: &mut Context<Workspace>) -> AnyElement {
    let host = cx.global::<AgentHost>();
    let runtime = host.get(agent);
    let version = runtime.version.clone();
    let error = runtime.error.clone();
    let path = runtime
        .binary
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| if agent.is_plugin() && runtime.status == AgentStatus::Missing { agent.missing_hint().into() } else { String::new() });
    let on = host.enabled(agent);
    let fix = on.then(|| AgentFix::for_runtime(agent, runtime)).flatten();
    let current = host.default_agent() == Some(agent);
    let setup = agent.setup();
    let status = runtime.status;
    let mono = cx.theme().mono_font_family.clone();
    let access = if on {
        format!("停用 {}", setup.name)
    } else {
        format!("启用 {}", setup.name)
    };
    let path_label = path.clone();
    h_flex()
        .id(("installed-agent", agent.index()))
        .w_full()
        .items_start()
        .gap(px(14.))
        .px(px(16.))
        .py(px(14.))
        .child(agents::mark(setup, 32.).when(!on, |e| e.opacity(0.45)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .when(!on, |e| e.opacity(0.45))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .min_h(px(22.))
                        .text_size(px(14.5))
                        .child(setup.name)
                        .when_some(version, |row, ver| {
                            row.child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(12.))
                                    .text_color(color(if status == AgentStatus::Outdated { theme::ACCENT_TEXT } else { theme::FAINT }))
                                    .child(ver),
                            )
                        })
                        .child(badge(
                            if !on { "已停用" } else { status.label() },
                            if !on {
                                theme::MUTED
                            } else if status == AgentStatus::Ready {
                                theme::GREEN
                            } else {
                                theme::ACCENT_TEXT
                            },
                        ))
                        .when(current, |row| {
                            row.child(
                                div()
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(alpha(theme::ACCENT, 0.12))
                                    .text_size(px(11.))
                                    .text_color(color(theme::ACCENT_TEXT))
                                    .child("默认"),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .mt(px(3.))
                        .min_w_0()
                        .gap(px(6.))
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child(
                            div()
                                .id(gpui_kit::SharedString::from(format!(
                                    "agent-path-{}",
                                    setup.cli
                                )))
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .font_family(mono)
                                .text_size(px(11.5))
                                .child(path)
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(path_label.clone())
                                        .build(window, cx)
                                }),
                        )
                        .child(div().flex_none().text_color(color(theme::FAINT)).child("·"))
                        .child(div().flex_none().child(setup.about)),
                )
                .when_some(error.filter(|_| fix.is_none()), |row, err| {
                    row.child(
                        div()
                            .mt(px(4.))
                            .text_size(px(12.))
                            .text_color(color(theme::ACCENT_TEXT))
                            .child(err),
                    )
                })
                .when_some(fix.as_ref(), |row, fix| row.child(v_flex().items_start().mt(px(9.)).gap(px(6.))
                    .text_size(px(12.5)).text_color(color(theme::MUTED))
                    .child(fix.detail.clone())
                    .child(fix_command(fix.command, cx))))
                .when(fix.is_none(), |row| row.child(h_flex().flex_wrap().mt(px(9.)).gap(px(4.)).children(
                    agent.descriptor().modes.iter().map(|entry| {
                        h_flex()
                            .id(gpui_kit::SharedString::from(format!(
                                "agent-mode-{}",
                                entry.label
                            )))
                            .h(px(22.))
                            .gap(px(5.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(color(theme::RAISED_2))
                            .text_size(px(12.))
                            .text_color(mode_color_of(entry.mode))
                            .child(Icon::new(mode_icon(entry.mode)).size(px(12.)))
                            .child(entry.label)
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(entry.description)
                                    .build(window, cx)
                            })
                    }),
                ))),
        )
        .child(
            h_flex().h(px(32.)).flex_none().gap(px(8.))
                .when_some(fix.as_ref(), |row, fix| row.child(fix_action(fix)))
                .child(
                div()
                    .id(gpui_kit::SharedString::from(format!(
                        "agent-toggle-{}",
                        setup.cli
                    )))
                    .role(Role::Switch)
                    .aria_label(access.clone())
                    .tab_index(0)
                    .focus_visible(|s| {
                        s.shadow(vec![gpui_kit::BoxShadow {
                            color: alpha(theme::ACCENT, 0.65),
                            offset: gpui_kit::point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(2.),
                            inset: false,
                        }])
                    })
                    .cursor_pointer()
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(access.clone()).build(window, cx)
                    })
                    .child(switch(on))
                    .on_click(cx.listener(move |workspace, _, window, cx| {
                        let result = cx.global_mut::<AgentHost>().set_enabled(agent, !on);
                        workspace.update_agents(result, window, cx);
                    })),
            ),
        )
        .into_any_element()
}

fn available_row(setup: AgentSetup, mono: gpui_kit::SharedString) -> AnyElement {
    let command = setup.install.unwrap_or_default();
    h_flex()
        .w_full()
        .items_start()
        .gap(px(14.))
        .py(px(14.))
        .px(px(16.))
        .child(agents::mark(setup, 32.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .min_h(px(22.))
                        .text_size(px(14.5))
                        .child(setup.name)
                        .child(badge("未安装", theme::MUTED)),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child(setup.about),
                )
                .child(
                    h_flex()
                        .self_start()
                        .max_w(relative(1.))
                        .mt(px(9.))
                        .gap(px(6.))
                        .pl(px(10.))
                        .pr(px(3.))
                        .h(px(28.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(color(theme::LINE_SOFT))
                        .bg(color(theme::FIELD))
                        .font_family(mono)
                        .text_size(px(12.))
                        .child(div().text_color(color(theme::FAINT)).child("$"))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(command),
                        )
                        .child(
                            icon_button(
                                gpui_kit::SharedString::from(format!("copy-install-{}", setup.cli)),
                                Lucide::Copy,
                                22.,
                            )
                            .role(Role::Button)
                            .aria_label(format!("复制 {} 安装命令", setup.name))
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(command.into()));
                                window.push_notification("已复制安装命令", cx);
                            }),
                        ),
                ),
        )
        .child(
            Button::new(gpui_kit::SharedString::from(format!(
                "install-{}",
                setup.cli
            )))
            .outline()
            .h(px(28.))
            .text_size(px(12.))
            .icon(Icon::new(Lucide::SquareTerminal))
            .label("在终端里安装")
            .on_click(move |_, window, cx| {
                if let Err(error) = install_in_terminal(command) {
                    window.push_notification(error, cx);
                }
            }),
        )
        .into_any_element()
}

pub(crate) fn fix_command(command: &'static str, cx: &gpui_kit::App) -> impl IntoElement {
    h_flex().max_w(relative(1.)).h(px(28.)).pl(px(10.)).pr(px(3.)).gap(px(6.))
        .rounded(px(8.)).border_1().border_color(color(theme::LINE_SOFT)).bg(color(theme::FIELD))
        .font_family(cx.theme().mono_font_family.clone()).text_size(px(12.)).text_color(color(theme::TEXT_2))
        .child(div().text_color(color(theme::ACCENT_TEXT)).child("$"))
        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(command))
        .child(icon_button("copy-agent-fix", Lucide::Copy, 22.).test_support().role(Role::Button).aria_label("复制命令")
            .tab_index(0).on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(command.into()));
                window.push_notification(format!("已复制 {command}"), cx);
            }))
}

pub(crate) fn fix_action(fix: &AgentFix) -> Button {
    let command = fix.command;
    Button::new("run-agent-fix").outline().h(px(28.)).text_size(px(12.))
        .icon(Icon::new(Lucide::SquareTerminal)).label(fix.action)
        .on_click(move |_, window, cx| {
            if let Err(error) = install_in_terminal(command) { window.push_notification(error, cx); }
        })
}

pub(crate) fn install_in_terminal(command: &'static str) -> Result<(), String> {
    // Only fixed registry commands are accepted here. No PATH, CLI output,
    // model text, or user-editable string is interpolated into AppleScript.
    if command.is_empty() {
        return Err("没有可用的安装命令".into());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "tell application \"Terminal\"",
                "-e",
                "activate",
                "-e",
                "do script (item 1 of argv)",
                "-e",
                "end tell",
                "-e",
                "end run",
                "--",
                command,
            ])
            .spawn()
            .map(|mut child| {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            })
            .map_err(|err| format!("打开终端失败：{err}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("此系统尚未接入终端，请复制命令".into())
    }
}

fn setting_row(title: &'static str, description: &'static str, control: AnyElement) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(14.))
        .px(px(16.))
        .py(px(13.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(div().text_size(px(14.)).child(title))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child(description),
                ),
        )
        .child(control)
        .into_any_element()
}

fn stepper(total: bool, value: usize, cx: &mut Context<Workspace>) -> AnyElement {
    let key = if total { "total-concurrency" } else { "agent-concurrency" };
    let step = |direction: isize, icon, disabled: bool| h_flex().id((key, (direction + 1) as usize))
        .size(px(28.)).flex_none().justify_center().rounded(px(8.)).text_color(color(theme::MUTED))
        .role(Role::Button).aria_label(if direction < 0 { "减少并发上限" } else { "增加并发上限" })
        .child(Icon::new(icon).size(px(14.)))
        .when(disabled, |button| button.opacity(0.45))
        .when(!disabled, |button| button.tab_index(0).cursor_pointer()
            .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
            .focus_visible(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
            .on_click(cx.listener(move |this, _, window, cx| this.adjust_concurrency(total, direction, window, cx))));
    h_flex()
        .h(px(30.))
        .rounded(px(9.))
        .bg(color(theme::RAISED))
        .border_1()
        .border_color(color(theme::LINE))
        .child(step(-1, Lucide::Minus, value == 1))
        .child(div().min_w(px(26.)).text_center().font_family(cx.theme().mono_font_family.clone())
            .text_size(px(13.)).text_color(color(theme::TEXT)).child(value.to_string()))
        .child(step(1, Lucide::Plus, value == 16))
        .into_any_element()
}

fn general_page(cx: &mut Context<Workspace>) -> AnyElement {
    let current = theme::preference(cx);
    let enabled = !cx.reduce_motion();
    let motion = switch(enabled)
        .id("general-motion")
        .test_support()
        .role(Role::Switch)
        .aria_label("动效")
        .aria_toggled(enabled.into())
        .tab_index(0)
        .cursor_pointer()
        .focus_visible(|style| style.shadow(vec![gpui_kit::BoxShadow {
            color: color(theme::ACCENT), offset: gpui_kit::point(px(0.), px(0.)),
            blur_radius: px(0.), spread_radius: px(2.), inset: false,
        }]))
        .on_click(cx.listener(move |_, _, window, cx| {
            if let Err(error) = theme::set_motion(!enabled, cx) {
                window.push_notification(format!("无法保存动效偏好：{error}"), cx);
            }
        }));
    let controls = h_flex()
        .gap(px(2.))
        .p(px(2.))
        .bg(color(theme::RAISED))
        .rounded(px(9.))
        .children(
            [
                (Preference::System, "跟随系统", Lucide::Monitor),
                (Preference::Light, "浅色", Lucide::Sun),
                (Preference::Dark, "深色", Lucide::Moon),
            ]
            .into_iter()
            .map(|(pref, label, glyph)| {
                Button::new(gpui_kit::SharedString::from(format!(
                    "appearance-{}",
                    label
                )))
                .ghost()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(7.))
                .text_size(px(12.5))
                .icon(Icon::new(glyph))
                .label(label)
                .selected(current == pref)
                .on_click(cx.listener(move |_, _, window, cx| {
                    if let Err(error) = theme::set_preference(pref, cx) {
                        window.push_notification(format!("无法保存外观偏好：{error}"), cx);
                    }
                    cx.notify();
                }))
            }),
        );
    v_flex()
        .child(heading("常规", "外观和基础行为。"))
        .child(group("外观", None, ""))
        .child(list(vec![
            setting_row("主题", "选「跟随系统」时，macOS 切换深浅色会跟着变", controls.into_any_element()),
            setting_row("动效", "控制执行状态的扫光，以及整个应用的界面动画。", motion.into_any_element()),
        ]))
        .child(group("应用", None, ""))
        .child(list([
            ("电脑操控", Lucide::Monitor, SettingsTab::Computer),
            ("关于", Lucide::Info, SettingsTab::About),
        ].into_iter().map(|(label, icon, target)| nav_row(label, icon, false)
            .on_click(cx.listener(move |workspace, _, window, cx| workspace.show_settings(target, window, cx)))
            .into_any_element()).collect()))
        .into_any_element()
}
