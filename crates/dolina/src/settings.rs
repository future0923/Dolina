//! Settings follows the workspace's own rail and keeps the chat panes alive.

use std::time::Instant;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::{Disableable, Selectable as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, Window,
    div, px, relative,
};

mod agent_page;
mod notifications;
mod cli;
pub(crate) use agent_page::AgentPage;
use crate::agents::{self, AgentKind};
use crate::host::{AgentFix, AgentHost, AgentStatus};
use crate::theme::{self, Preference, alpha, color};
use crate::widgets::{icon_button, switch, window_drag_area};
use crate::workspace::{CloseSettings, Workspace};

pub(crate) const HEADING_DESCRIPTION_MAX_WIDTH: f32 = 640.;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SettingsTab {
    General,
    Notifications,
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
    let agents = tab == SettingsTab::Agents;
    let notices = tab == SettingsTab::Notifications;
    let nav_width = if notices {
        if viewport <= 720. { 126. } else if viewport <= 1100. { 174. } else { 288. }
    } else if tab==SettingsTab::Models {if viewport<=720.{128.}else if viewport<=1000.{174.}else{288.}}else if agents {
        if viewport <= 650. { 126. } else if viewport <= 900. { 174. } else { 288. }
    } else if models_narrow { 126. } else if available < 810. && !matches!(tab, SettingsTab::Memory | SettingsTab::Instructions) { 228. } else { 288. };
    let compact = available - nav_width < 670.;
    let pad = if agents && viewport <= 650. { 14. } else if agents && viewport <= 900. { 22. } else { 40. };
    let nav = v_flex().id("settings-nav").overflow_y_scroll()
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
                ("通知", Lucide::Bell, Some(SettingsTab::Notifications)),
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
                nav_row(label, glyph, current).test_support().on_click(cx.listener(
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
                .when(!models_narrow && !(agents && viewport <= 900.) && !(notices && viewport <= 720.), |row| row.child(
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
        SettingsTab::Agents => agent_page::render(&workspace.agent_page, (available - nav_width).min(908.) - pad*2., window, cx),
        SettingsTab::General => general_page(cx),
        SettingsTab::Notifications => notifications::page(workspace, viewport, window, cx),
        SettingsTab::Shortcuts => shortcuts_page(cx),
        SettingsTab::About => about.unwrap_or_else(|| div().into_any_element()),
        SettingsTab::Models => models.map_or_else(|| div().into_any_element(), |page| page.into_any_element()),
        SettingsTab::Instructions => workspace.instructions_page.clone().map_or_else(|| div().into_any_element(), |page| page.into_any_element()),
        _ => crate::plugins::settings_pages::render(tab, viewport, workspace, window, cx),
    };
    h_flex()
        .id("settings-page")
        .test_support()
        .key_context("DolinaSettings")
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
                        .max_w(px(if notices { 840. } else if agents || tab==SettingsTab::Models { 908. } else { 1040. }))
                        .mx_auto()
                        .px(px(if notices && viewport<=1100. { if viewport<=720. {14.} else {22.} } else if tab==SettingsTab::Models && viewport<=1000.{if viewport<=720.{14.}else{22.}}else if agents { pad } else if models_narrow { 16. } else if compact && !matches!(tab, SettingsTab::Shortcuts | SettingsTab::Models | SettingsTab::Memory | SettingsTab::Instructions) { 24. } else { 40. }))
                        .pt(px(if notices && viewport <= 720. {32.} else if notices && viewport <= 1100. {42.} else if agents && viewport <= 900. { 42. } else { 60. }))
                        .pb(px(if notices && viewport <= 720. {32.} else if notices && viewport <= 1100. {42.} else if agents && viewport <= 900. { 42. } else { 64. }))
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
        if !action.starts_with("dolina") { continue; }
        let context = binding.predicate().map_or(String::new(), |predicate| predicate.to_string());
        let shortcut = binding.keystrokes().iter().map(|key| key.display(os).to_string()).collect::<Vec<_>>().join(" ");
        let entry = (context, shortcut.clone());
        if bindings.insert(entry.clone(), action).is_some_and(|previous| previous != action) { conflicts.insert(shortcut); }
    }
    v_flex().id("shortcuts-page").test_support()
        .child(heading("快捷键", "查看当前可用的按键和生效范围。此页仅供查看。"))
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
        .flex_none().role(Role::Button)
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
