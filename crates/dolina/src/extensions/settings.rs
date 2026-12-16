use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, WindowExt as _, dialog::DialogEntrance, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement as _,
    KeyBinding, PathPromptOptions, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, actions, div,
    px, relative,
};

use super::{
    Base, Library, Result, Scope, Transport, bridge, catalog, err, knowledge, oauth, root,
};
use crate::settings::{HEADING_DESCRIPTION_MAX_WIDTH, SettingsTab};
use crate::theme::{self, color};
use crate::workspace::Workspace;

pub(crate) mod claude_ui;
mod declarative_dialog;
mod conversation;
mod plugin_page;
mod service_environment;
mod project_ui;
mod skill_update;
mod mcp_dialog;
mod embedding_ui;
mod memory_ui;
pub(crate) use memory_ui::memory_page;
mod worker_ui;
mod worker_dev_ui;
pub(super) mod navigation;
pub(crate) use navigation::Jump;

type Mutation = fn(&mut Library);

pub(crate) fn action(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    primary: bool,
) -> impl IntoElement + InteractiveElement + StatefulInteractiveElement + Styled + gpui_kit::ParentElement {
    let label = label.into();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .h(px(28.))
        .flex_none()
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(8.))
        .border_1()
        .border_color(if primary {
            color(theme::ACCENT)
        } else {
            color(theme::LINE)
        })
        .bg(if primary {
            color(theme::ACCENT)
        } else {
            color(theme::MAIN)
        })
        .text_color(if primary {
            color(theme::ACCENT_INK)
        } else {
            color(theme::TEXT_2)
        })
        .text_size(px(12.5))
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|item| item.opacity(0.84))
        .focus_visible(|item| item.border_color(color(theme::ACCENT_TEXT)))
        .when_some(icon, |item, icon| item.child(Icon::new(icon).size(px(14.))))
        .child(label)
}

fn command(
    id: impl Into<ElementId>,
    icon: IconName,
    label: &'static str,
    primary: bool,
    route: FormKind,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let route = std::rc::Rc::new(route);
    let keyboard = route.clone();
    action(id, Some(icon), label, primary)
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                open(keyboard.as_ref().clone(), window, cx);
            }
        }))
        .on_click(cx.listener(move |_, _, window, cx| open(route.as_ref().clone(), window, cx)))
        .into_any_element()
}

fn heading(title: &'static str, description: &'static str, buttons: Vec<AnyElement>) -> Div {
    h_flex()
        .items_start()
        .flex_wrap()
        .gap(px(14.))
        .child(
            v_flex()
                .flex_grow(1.)
                .flex_basis(px(350.))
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
                        .child(description),
                ),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(8.))
                .ml_auto()
                .self_center()
                .children(buttons),
        )
}

fn section(name: &'static str, count: Option<usize>, detail: &'static str) -> Div {
    h_flex()
        .flex_wrap()
        .mt(px(28.))
        .mb(px(8.))
        .px(px(2.))
        .gap(px(7.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .child(name)
        .when_some(count, |head, count| {
            head.child(
                div()
                    .text_color(color(theme::FAINT))
                    .child(count.to_string()),
            )
        })
        .child(div().flex_1())
        .child(div().text_color(color(theme::FAINT)).child(detail))
}

fn list(items: impl IntoIterator<Item = AnyElement>) -> Div {
    v_flex()
        .w_full()
        .rounded(px(13.))
        .border_1()
        .border_color(color(theme::LINE))
        .bg(color(theme::MAIN))
        .children(items.into_iter().enumerate().map(|(index, item)| {
            div()
                .when(index > 0, |row| {
                    row.border_t_1().border_color(color(theme::LINE_SOFT))
                })
                .child(item)
        }))
}

fn paragraph(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.5))
        .line_height(relative(1.5))
        .text_color(color(theme::MUTED))
        .child(text.into())
}

fn inline_note(icon: IconName, text: impl Into<SharedString>, warning: bool) -> Div {
    let tone = if warning { theme::ORANGE } else { theme::SLATE };
    h_flex()
        .items_start()
        .gap(px(8.))
        .px(px(11.))
        .py(px(9.))
        .rounded(px(10.))
        .border_1()
        .border_color(if warning {
            theme::alpha(tone, 0.25)
        } else {
            color(theme::LINE_SOFT)
        })
        .bg(theme::alpha(tone, if warning { 0.08 } else { 0.06 }))
        .child(
            Icon::new(icon)
                .size(px(14.))
                .flex_none()
                .mt(px(2.))
                .text_color(color(tone)),
        )
        .child(
            paragraph(text)
                .flex_1()
                .min_w_0()
                .text_color(color(if warning { theme::TEXT_2 } else { theme::MUTED })),
        )
}

fn badge(text: impl Into<SharedString>) -> Div {
    div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(5.))
        .bg(color(theme::RAISED))
        .text_color(color(theme::MUTED))
        .text_size(px(11.))
        .child(text.into())
}

fn retrieval_row(title: &'static str, detail: impl Into<SharedString>, progress: Option<AnyElement>, control: AnyElement) -> AnyElement {
    h_flex().gap(px(14.)).px(px(16.)).py(px(13.))
        .child(v_flex().flex_1().min_w_0().gap(px(3.))
            .child(div().text_size(px(14.)).text_color(color(theme::TEXT)).child(title))
            .child(paragraph(detail)).children(progress))
        .child(div().min_w_0().max_w(relative(0.58)).child(control))
        .into_any_element()
}

fn row(
    icon: Option<IconName>,
    title: impl Into<SharedString>,
    info: impl Into<SharedString>,
    meta: Vec<String>,
    controls: Vec<AnyElement>,
) -> AnyElement {
    row_with_source(icon, title, info, meta, controls, None)
}

fn row_with_source(
    icon: Option<IconName>,
    title: impl Into<SharedString>,
    info: impl Into<SharedString>,
    meta: Vec<String>,
    controls: Vec<AnyElement>,
    source: Option<AnyElement>,
) -> AnyElement {
    row_with_detail(icon, title, info, meta, controls, source, None)
}

fn row_with_detail(
    icon: Option<IconName>,
    title: impl Into<SharedString>,
    info: impl Into<SharedString>,
    meta: Vec<String>,
    controls: Vec<AnyElement>,
    source: Option<AnyElement>,
    detail: Option<AnyElement>,
) -> AnyElement {
    h_flex()
        .min_h(px(57.))
        .px(px(15.))
        .py(px(11.))
        .gap(px(12.))
        .when_some(icon, |row, icon| {
            row.child(
                h_flex()
                    .size(px(34.))
                    .flex_none()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(color(theme::RAISED))
                    .text_color(color(theme::MUTED))
                    .child(Icon::new(icon).size(px(16.))),
            )
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(7.))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.into())
                        .children(source)
                        .children(meta.into_iter().map(badge)),
                )
                .child(paragraph(info))
                .children(detail),
        )
        .when(!controls.is_empty(), |row| {
            row.child(
                h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.))
                    .children(controls),
            )
        })
        .into_any_element()
}

fn empty(message: &'static str) -> AnyElement {
    paragraph(message).p(px(16.)).into_any_element()
}

fn show_result(result: Result<()>, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Err(error) = result {
        window.push_notification(error, cx);
    }
    cx.notify();
}

fn switch(
    id: String,
    label: String,
    on: bool,
    update: impl Fn(&mut Library) + 'static,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    switch_control(id, label, on, update, cx).into_any_element()
}

fn switch_control(
    id: String,
    label: String,
    on: bool,
    update: impl Fn(&mut Library) + 'static,
    cx: &mut Context<Workspace>,
) -> gpui_kit::Stateful<Div> {
    let update = std::rc::Rc::new(update);
    let keyboard = update.clone();
    h_flex()
        .id(id)
        .role(Role::Switch)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .rounded_full()
        .focus_visible(|item| item.opacity(0.68))
        .child(crate::widgets::switch(on))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                cx.stop_propagation();
                show_result(
                    Library::update(&root(), |state| {
                        keyboard(state);
                        Ok(())
                    }),
                    window,
                    cx,
                );
            }
        }))
        .on_click(cx.listener(move |_, _, window, cx| {
            show_result(
                Library::update(&root(), |state| {
                    update(state);
                    Ok(())
                }),
                window,
                cx,
            );
        }))
}

fn flag(
    key: &'static str,
    title: &'static str,
    detail: &'static str,
    value: bool,
    change: Mutation,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    row(
        None,
        title,
        detail,
        vec![],
        vec![switch(key.into(), title.into(), value, change, cx)],
    )
}

fn owned_rows(entries: Vec<catalog::OwnedEntry>, icon: IconName) -> Vec<AnyElement> {
    if entries.is_empty() {
        return vec![empty("没有扫描到 Agent 自己配置的项目。")];
    }
    entries
        .into_iter()
        .map(|entry| {
            row(
                Some(icon),
                entry.name,
                entry.path.display().to_string(),
                vec![entry.agent.unwrap_or("多个 Agent").into(), "只读".into()],
                vec![],
            )
        })
        .collect()
}

fn rescan(cx: &mut Context<Workspace>) -> AnyElement {
    action(
        "extensions-rescan",
        Some(IconName::RefreshCw),
        "重新扫描",
        false,
    )
    .on_click(cx.listener(|_, _, window, cx| {
        project_ui::invalidate(cx);
        cx.notify();
        window.push_notification("正在重新读取项目来源和 Agent 自带配置", cx);
    }))
    .into_any_element()
}

pub(crate) fn load_error(error: &str) -> AnyElement {
    paragraph(format!("无法读取扩展库：{error}")).into_any_element()
}

pub(crate) fn plugins_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { state, viewport, workspace, window, cx, .. } = view;
    plugin_page::render(state, viewport, workspace, window, cx).into_any_element()
}

pub(crate) fn mcp_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { state, workspace, window, cx, .. } = view;
    let owned = catalog::agent_owned();
    let cards = state
        .mcp
        .iter()
        .map(|server| {
            let id = server.name.clone();
            let source = navigation::source(state, server.owner.as_deref());
            let scope_chip = || h_flex().h(px(24.)).gap(px(6.)).px(px(6.))
                .rounded(px(7.)).bg(color(theme::RAISED)).text_size(px(12.)).text_color(color(theme::TEXT_2));
            let mut agent_scope = h_flex().flex_wrap().gap(px(4.));
            if let Some(ids) = &server.options.agents {
                for agent in crate::agents::AgentKind::all() {
                    if ids.contains(agent.descriptor().id) {
                        let setup = agent.setup();
                        agent_scope = agent_scope.child(scope_chip().child(crate::agents::mark(setup, 16.)).child(setup.name));
                    }
                }
            } else {
                agent_scope = agent_scope.child(scope_chip().child("所有 Agent"));
            }
            let card = div()
                .mb(px(8.))
                .rounded(px(13.))
                .border_1()
                .border_color(color(theme::LINE))
                .child(row_with_detail(
                    Some(IconName::Server),
                    server.name.clone(),
                    server.transport.label(),
                    vec![
                        if server.options.manual { "只在手动开启时".into() } else { server.scope.label() },
                        server.secret_name.as_ref().map_or_else(
                            || {
                                if server.ask_writes {
                                    "写操作逐次审批".into()
                                } else {
                                    "只读工具".into()
                                }
                            },
                            |_| "密钥已保存".into(),
                        ),
                    ],
                    vec![
                        command(
                            format!("mcp-write-{id}"),
                            IconName::ShieldCheck,
                            "权限",
                            false,
                            FormKind::McpWrite(server.clone()),
                            cx,
                        ),
                        command(
                            format!("mcp-tools-{id}"),
                            IconName::List,
                            "查看工具",
                            false,
                            FormKind::Probe(server.clone()),
                            cx,
                        ),
                        switch(
                            format!("mcp-{id}"),
                            format!("启用 MCP 服务 {}", server.name),
                            server.on,
                            move |state| {
                                if let Some(item) =
                                    state.mcp.iter_mut().find(|item| item.name == id)
                                {
                                    item.on = !item.on;
                                }
                            },
                            cx,
                        ),
                    ],
                    source,
                    Some(agent_scope.into_any_element()),
                ))
                .when_some(mcp_dialog::login_row(server, cx), |card, row| card.child(row))
                .into_any_element();
            navigation::target(workspace, SettingsTab::Mcp, &server.name, card, window, cx)
        })
        .collect::<Vec<_>>();
    v_flex()
        .child(heading(
            "MCP 服务",
            "Agent 能调用的外部工具。由 Dolina 统一交给 Agent，不改 Agent 自己的配置；密钥存在系统钥匙串，每次调用都有记录。",
            vec![
                rescan(cx),
                command(
                    "add-mcp",
                    IconName::Plus,
                    "手动添加",
                    false,
                    FormKind::Mcp {
                        name: String::new(),
                        transport: String::new(),
                    },
                    cx,
                ),
                command("mcp-registry", IconName::Search, "从 MCP 注册表找", true, FormKind::Registry, cx),
            ],
        ))
        .child(section("交给 Agent 的方式", None, ""))
        .child(list([flag(
            "merge-mcp",
            "合并成一个入口",
            if state.merge_mcp {
                "Agent 开场只看到一个查找工具的入口，用到时再查具体工具。"
            } else {
                "每个服务单独交给 Agent。"
            },
            state.merge_mcp,
            |state| state.merge_mcp = !state.merge_mcp,
            cx,
        )]))
        .when(!state.mcp_write_rules.is_empty(), |page| {
            let heading = section(
                "项目里总是允许的写操作",
                Some(state.mcp_write_rules.len()),
                "只在对应项目的普通单聊里生效；工具有变化会重新询问",
            )
            .id("mcp-project-rules-heading")
            .test_support()
            .into_any_element();
            page.child(navigation::target(workspace, SettingsTab::Mcp, PROJECT_RULES, heading, window, cx))
                .child(list(state.mcp_write_rules.iter().enumerate().map(|(index, rule)| rule_row(index, rule, cx))))
        })
        .child(section(
            "Dolina 管理",
            Some(cards.len()),
            "测试只读取工具列表，不会调用工具",
        ))
        .when(cards.is_empty(), |page| {
            page.child(list([empty("还没有添加 MCP 服务。")]))
        })
        .children(cards)
        .child(project_ui::render(workspace, state, true, cx))
        .child(section(
            "Agent 自己配置的",
            Some(owned.mcp.len()),
            "由 Agent 自己加载，这里只读",
        ))
        .child(list(owned_rows(owned.mcp, IconName::Server))).into_any_element()
}

const PROJECT_RULES: &str = "mcp-project-rules";

/// Settings → MCP 服务, scrolled to the project approvals.
pub(crate) fn show_project_rules(window: &mut Window, cx: &mut App) {
    navigation::go(SettingsTab::Mcp, PROJECT_RULES.into(), window, cx);
}

fn approved_label(at: u64) -> String {
    if at == 0 {
        return "早前批准".into();
    }
    if agent_core::now_ms().saturating_sub(at) < 60_000 {
        return "刚刚批准".into();
    }
    crate::timeline::message_time(at).map_or_else(|| "早前批准".into(), |(short, _)| format!("{short} 批准"))
}

fn rule_row(index: usize, rule: &super::mcp_rules::Rule, cx: &mut Context<Workspace>) -> AnyElement {
    let project = crate::store::project_name(&rule.project);
    let revoke = std::rc::Rc::new(FormKind::RevokeRule(rule.clone()));
    let keyboard = revoke.clone();
    h_flex()
        .id(("mcp-project-rule", index))
        .test_support()
        .min_h(px(57.))
        .px(px(15.))
        .py(px(11.))
        .gap(px(12.))
        .child(
            h_flex()
                .size(px(34.))
                .flex_none()
                .justify_center()
                .rounded(px(8.))
                .bg(color(theme::RAISED))
                .text_color(color(theme::MUTED))
                .child(Icon::new(IconName::ShieldCheck).size(px(16.))),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap(px(7.))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .child(div().font_family(gpui_kit::component::ActiveTheme::theme(&**cx).mono_font_family.clone()).child(rule.tool.clone()))
                        .child(
                            h_flex()
                                .h(px(19.))
                                .px(px(6.))
                                .rounded(px(6.))
                                .bg(color(theme::RAISED))
                                .text_size(px(11.))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(color(theme::MUTED))
                                .child(rule.server.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .mt(px(3.))
                        .gap(px(4.))
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child(Icon::new(IconName::Folder).size(px(12.)))
                        .child(format!("{project} · {} · 用过 {} 次", approved_label(rule.approved_at), rule.uses)),
                ),
        )
        .child(
            action(("revoke-project-write", index), None, "撤回", false)
                .aria_label(format!("撤回 {} 在 {project} 的批准", rule.tool))
                .on_click(move |_, window, cx| open((*revoke).clone(), window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        open((*keyboard).clone(), window, cx);
                    }
                }),
        )
        .into_any_element()
}

/// The tag beside a tool the user approved for a project.
fn rule_tag(project: String) -> AnyElement {
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(color(theme::LINE))
        .line_height(px(18.))
        .text_size(px(11.))
        .text_color(color(theme::MUTED))
        .child(format!("{project} 内总是允许"))
        .into_any_element()
}

pub(crate) fn skills_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { state, data, workspace, window, cx, .. } = view;
    let owned = catalog::agent_owned();
    let heading_focus = window.use_keyed_state("skill-page-heading", cx, |_, cx| cx.focus_handle())
        .read(cx).clone();
    let rows = state
        .skills
        .iter()
        .map(|skill| {
            let id = skill.id.clone();
            let mut meta = vec![skill.scope.label()];
            if skill.slash_only {
                meta.push("仅手动调用".into());
            }
            let focus = window.use_keyed_state(
                SharedString::from(format!("skill-toggle-focus-{id}")), cx, |_, cx| cx.focus_handle(),
            ).read(cx).clone();
            let mut controls = Vec::new();
            if skill.source.as_ref().is_some_and(|source| source.update.is_some()) {
                controls.push(skill_update::entry(skill, &focus, &heading_focus, data, window, cx));
            }
            let only = skill.agents.as_ref().filter(|agents| !agents.is_empty()).map(|agents| {
                let names = agents.iter().map(|agent| super::memory::agent_name(agent)).collect::<Vec<_>>().join("、");
                let tip = SharedString::from(format!("只交给 {names}，其他 Agent 的对话里没有这个技能"));
                h_flex()
                    .id(SharedString::from(format!("skill-agents-{id}")))
                    .h(px(19.))
                    .px(px(6.))
                    .gap(px(4.))
                    .rounded(px(6.))
                    .bg(color(theme::RAISED))
                    .text_color(color(theme::MUTED))
                    .text_size(px(11.))
                    .children(agents.iter().filter_map(|agent| crate::agents::AgentKind::from_id(agent)).map(|agent| {
                        crate::agents::mark(agent.setup(), 12.).rounded(px(4.)).text_size(px(8.5))
                    }))
                    .child(format!("只给 {names}"))
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                    .into_any_element()
            });
            let source = navigation::source(state, skill.owner.as_deref()).or_else(|| {
                skill.source.as_ref().map(|source| h_flex().gap(px(7.))
                    .child(badge("Dolina"))
                    .when(source.update.as_ref().is_some_and(|update| update.removed), |row| row.child(skill_update::removed_badge()))
                    .into_any_element())
            });
            let source = match (source, only) {
                (Some(source), Some(only)) => Some(h_flex().gap(px(7.)).child(source).child(only).into_any_element()),
                (source, only) => source.or(only),
            };
            controls.push(switch_control(
                format!("skill-{id}"),
                format!("启用技能 {}", skill.name),
                skill.on,
                move |state| {
                    if let Some(item) = state.skills.iter_mut().find(|item| item.id == id) {
                        item.on = !item.on;
                    }
                },
                cx,
            ).track_focus(&focus.tab_stop(true)).into_any_element());
            let card = row_with_detail(
                Some(IconName::WandSparkles),
                skill.name.clone(),
                skill.description.clone(),
                meta,
                controls,
                source,
                skill.source.as_ref().map(|source| skill_update::metadata(source, cx)),
            );
            navigation::target(workspace, SettingsTab::Skills, &skill.id, card, window, cx)
        })
        .collect::<Vec<_>>();
    v_flex()
        .child(heading(
            "技能",
            "给 Agent 的操作指南。Agent 按描述选用，也可以在输入框里用 / 调用。",
            vec![
                rescan(cx),
                command(
                    "add-skill",
                    IconName::Folder,
                    "手动添加",
                    false,
                    FormKind::Skill,
                    cx,
                ),
                command(
                    "skill-market",
                    IconName::Search,
                    "从 skills.sh 找",
                    true,
                    FormKind::SkillMarket,
                    cx,
                ),
            ],
        ).track_focus(&heading_focus))
        .child(section("交给 Agent 的方式", None, ""))
        .child(list([flag(
            "skill-index",
            "技能目录",
            if state.skill_index {
                "开场只交给 Agent 一份技能目录（名称和描述），用到哪个再读全文。"
            } else {
                "分别交给 Agent；没有技能接口的 ACP 适配器继续使用索引。"
            },
            state.skill_index,
            |state| state.skill_index = !state.skill_index,
            cx,
        )]))
        .child(section(
            "Dolina 管理",
            Some(rows.len()),
            "同名时以 Agent 自带的为准",
        ))
        .child(list(if rows.is_empty() {
            vec![empty("还没有添加技能。")]
        } else {
            rows
        }))
        .child(project_ui::render(workspace, state, false, cx))
        .child(section(
            "Agent 自己加载的",
            Some(owned.skills.len()),
            "不重复注入",
        ))
        .child(list(owned_rows(owned.skills, IconName::WandSparkles))).into_any_element()
}

pub(crate) fn knowledge_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { state, data, workspace, window, cx, .. } = view;
    let data = data.to_path_buf();
    let mut bases = state
        .knowledge
        .iter()
        .map(|base| {
            let id = base.id.clone();
            let summary = knowledge::summary(&data, &id).ok().flatten();
            let info = summary.map_or_else(
                || format!("{} · 尚未建索引", base.dir.display()),
                |status| {
                    format!(
                        "{} · {} 个文件 · {} 段 · 跳过 {}",
                        base.dir.display(),
                        status.files,
                        status.chunks,
                        status.skipped
                    )
                },
            );
            let pending = summary.filter(|s| base.on && state.embedding.enabled() && s.pending_vectors > 0);
            let mode = if summary.is_some_and(|s| s.semantic) && state.embedding.enabled() {
                "全文 + 语义"
            } else {
                "全文"
            };
            let labels = h_flex().flex_wrap().gap(px(7.))
                .children(navigation::source(state, base.owner.as_deref()))
                .child(badge(base.scope.label()))
                .child(badge(mode))
                .when_some(pending, |r, s| r.child(embedding_ui::warning(format!("{} 段还没算向量", s.pending_vectors))));
            let card = row_with_detail(
                Some(IconName::FileText),
                base.name.clone(),
                info,
                vec![],
                vec![
                    command(
                        format!("reindex-{id}"),
                        IconName::RefreshCw,
                        "重建索引",
                        false,
                        FormKind::Reindex(base.clone()),
                        cx,
                    ),
                    switch(
                        format!("knowledge-{id}"),
                        format!("启用知识库 {}", base.name),
                        base.on,
                        move |state| {
                            if let Some(item) =
                                state.knowledge.iter_mut().find(|item| item.id == id)
                            {
                                item.on = !item.on;
                            }
                        },
                        cx,
                    ),
                ],
                Some(labels.into_any_element()),
                pending.map(|s| {
                    let minutes = s.retry_at.unwrap_or_default().saturating_sub(agent_core::now_ms()).div_ceil(60_000);
                    let hint = if minutes == 0 { "全文可查 · 即将自动重试".into() } else { format!("全文可查 · {minutes} 分钟后自动重试") };
                    paragraph(hint).into_any_element()
                }),
            );
            navigation::target(workspace, SettingsTab::Knowledge, &base.id, card, window, cx)
        })
        .collect::<Vec<_>>();
    bases.insert(
        0,
        row(
            Some(IconName::MessageSquare),
            "以前的对话",
            "只索引 Dolina 保存的单聊文字。只能在原项目里检索，不收工具输出或附件。",
            vec![
                "内置".into(),
                if state.history {
                    "已开启"
                } else {
                    "未开启"
                }
                .into(),
            ],
            vec![command(
                "history-knowledge",
                IconName::Settings,
                if state.history {
                    "关闭对话索引"
                } else {
                    "启用对话索引"
                },
                false,
                FormKind::History(state.history),
                cx,
            )],
        ),
    );
    let step = |id, title: &'static str, icon, delta, cx: &mut Context<Workspace>| {
        use gpui_kit::component::button::ButtonVariants as _;
        Button::new(id).ghost().icon(icon).accessibility_label(title)
            .size(px(28.)).p_0().rounded(px(8.))
            .on_click(cx.listener(move |_, _, window, cx| {
                show_result(
                    Library::update(&root(), |state| {
                        state.top_k = state.top_k.saturating_add_signed(delta).clamp(2, 12);
                        Ok(())
                    }), window, cx,
                );
            }))
    };
    v_flex()
        .child(heading(
            "知识库",
            "你交给 Agent 检索的本地资料。检索片段附相对文件路径和行号。",
            vec![
                command(
                    "search-knowledge",
                    IconName::Search,
                    "检索知识库",
                    false,
                    FormKind::SearchKnowledge,
                    cx,
                ),
                command(
                    "add-knowledge",
                    IconName::Plus,
                    "新建知识库",
                    true,
                    FormKind::Knowledge,
                    cx,
                ),
            ],
        ))
        .child(section(
            "已建的知识库",
            Some(bases.len()),
            "Agent 会自己查，也可以在输入框里 @ 一个知识库",
        ))
        .child(list(bases))
        .child(section("检索", None, "记忆也用这里的设置"))
        .child(list([
            embedding_ui::semantic_row(state, window, cx),
            retrieval_row(
                "每次最多带出", "一次检索返回的段落数，每段都附出处", None,
                h_flex().h(px(30.)).rounded(px(9.)).border_1().border_color(color(theme::LINE))
                    .child(step("top-k-minus", "减少", IconName::Minus, -1, cx))
                    .child(div().min_w(px(26.)).text_center().text_size(px(13.)).child(format!("{} 段", state.top_k)))
                    .child(step("top-k-plus", "增加", IconName::Plus, 1, cx)).into_any_element(),
            ),
        ])).into_any_element()
}

/// An app's own icon, or a plain tile while macOS can't give one.
pub(crate) fn app_icon(bundle_id: &str, size: f32) -> AnyElement {
    use gpui_kit::StyledImage as _;
    match super::computer::app_icon(&root(), bundle_id) {
        Some(path) => gpui_kit::img(path)
            .size(px(size))
            .flex_none()
            .object_fit(gpui_kit::ObjectFit::Contain)
            .into_any_element(),
        None => h_flex()
            .size(px(size))
            .flex_none()
            .justify_center()
            .rounded(px(size * 0.24))
            .bg(color(theme::RAISED))
            .text_color(color(theme::MUTED))
            .child(Icon::new(IconName::Monitor).size(px(size * 0.5)))
            .into_any_element(),
    }
}

/// 「电脑操控」: the apps Dolina may use without asking, each revocable.
pub(crate) fn computer_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { data, cx, .. } = view;
    let apps = super::computer::allowed_apps(data);
    let rows: Vec<AnyElement> = apps
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let bundle = item.app.bundle_id.clone();
            let keyboard = bundle.clone();
            let revoke = move |workspace: &mut Workspace, bundle: &str, window: &mut Window, cx: &mut Context<Workspace>| {
                let _ = workspace;
                show_result(super::computer::revoke_app(&root(), bundle), window, cx);
            };
            h_flex()
                .id(("computer-app", index))
                .test_support()
                .min_h(px(68.))
                .px(px(16.))
                .py(px(12.))
                .gap(px(14.))
                .child(app_icon(&item.app.bundle_id, 36.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).truncate().child(item.app.name.clone()))
                        .child(paragraph("Dolina 无需询问即可使用此应用")),
                )
                .child(
                    h_flex()
                        .id(("computer-revoke", index))
                        .test_support()
                        .role(Role::Button)
                        .aria_label(format!("不再始终允许「{}」", item.app.name))
                        .tab_index(0)
                        .size(px(32.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(gpui_kit::transparent_black())
                        .bg(theme::alpha(theme::RED, 0.14))
                        .text_color(color(theme::RED))
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::alpha(theme::RED, 0.22)))
                        .focus_visible(|button| button.border_color(color(theme::RED)))
                        .child(Icon::new(IconName::Trash).size(px(15.)))
                        .on_click(cx.listener(move |workspace, _, window, cx| revoke(workspace, &bundle, window, cx)))
                        .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                revoke(workspace, &keyboard, window, cx);
                            }
                        })),
                )
                .into_any_element()
        })
        .collect();
    v_flex()
        .child(heading("电脑操控", "管理 Dolina 如何使用你电脑上的其他应用程序", vec![]))
        .child(section("始终允许的应用", None, ""))
        .child(list(if rows.is_empty() {
            vec![empty("还没有始终允许的应用。Agent 第一次用到某个应用时会先问你，选「始终允许」后会出现在这里。")]
        } else {
            rows
        }))
        .into_any_element()
}

#[derive(Clone)]
enum SessionToggle {
    Plugin(String, PathBuf),
    Mcp(String),
    ManualMcp(String, Transport),
    Base(String),
    Memory,
}

fn session_row(
    session: &Entity<crate::session::Session>,
    key: SessionToggle,
    title: String,
    detail: String,
    on: bool,
) -> AnyElement {
    let id = match &key {
        SessionToggle::Plugin(id, _) => format!("session-extension-plugin-{id}"),
        SessionToggle::Mcp(name) | SessionToggle::ManualMcp(name, _) => format!("session-extension-mcp-{name}"),
        SessionToggle::Base(id) => format!("session-extension-base-{id}"),
        SessionToggle::Memory => "session-extension-memory".into(),
    };
    let icon = match key {
        SessionToggle::Plugin(..) => IconName::Grid2x2,
        SessionToggle::Mcp(..) | SessionToggle::ManualMcp(..) => IconName::Server,
        SessionToggle::Base(..) => IconName::FileText,
        SessionToggle::Memory => IconName::Brain,
    };
    let binding = session.clone();
    let update = move |cx: &mut App| {
        binding.update(cx, |session, cx| {
            let toggles = &mut session.extension_overrides;
            match &key {
                SessionToggle::Plugin(id, dir) => {
                    if toggles.plugin_on.get(id) == Some(dir) {
                        toggles.plugin_on.remove(id);
                    } else if Library::load(&root()).is_ok_and(|library| {
                        library.plugins.iter().any(|plugin| {
                            plugin.id == *id && plugin.dir == *dir && plugin.on
                                && plugin.scope == super::PluginScope::Manual
                        })
                    }) {
                        toggles.plugin_on.insert(id.clone(), dir.clone());
                    }
                }
                SessionToggle::ManualMcp(name, transport) => {
                    toggles.mcp_off.remove(name);
                    if toggles.manual_mcp_on.remove(name).is_none() { toggles.manual_mcp_on.insert(name.clone(), transport.clone()); }
                }
                SessionToggle::Mcp(name) => {
                    if !toggles.mcp_off.remove(name) {
                        toggles.mcp_off.insert(name.clone());
                    }
                }
                SessionToggle::Base(id) => {
                    if !toggles.knowledge_off.remove(id) {
                        toggles.knowledge_off.insert(id.clone());
                    }
                }
                SessionToggle::Memory => toggles.memory_off = !toggles.memory_off,
            }
            session.extension_overrides_changed(cx);
        })
    };
    let key_update = update.clone();
    let toggle = h_flex()
        .id(id)
        .test_support()
        .role(Role::Switch)
        .aria_label(title.clone())
        .aria_toggled(if on { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False })
        .tab_index(0)
        .cursor_pointer()
        .rounded_full()
        .focus_visible(|button| button.opacity(0.68))
        .child(crate::widgets::switch(on))
        .on_click(move |_, _, cx| update(cx))
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                key_update(cx);
            }
        })
        .into_any_element();
    conversation::compact_row(icon, title, detail, toggle).into_any_element()
}

fn group_mcp_available(library: &Library, project: &Path, service: &super::Mcp) -> bool {
    service.on
        && service.scope.includes(project)
        && library.owner_active(service.owner.as_deref(), project, &Default::default())
}

const GROUP_EXTENSION_CONTEXT: &str = "GroupExtensionPanel";
actions!(dolina_group_extensions, [GroupExtensionNext, GroupExtensionPrevious, GroupExtensionToggle]);

pub(crate) fn group_extension_keys() -> [KeyBinding; 4] {
    [
        KeyBinding::new("tab", GroupExtensionNext, Some(GROUP_EXTENSION_CONTEXT)),
        KeyBinding::new("shift-tab", GroupExtensionPrevious, Some(GROUP_EXTENSION_CONTEXT)),
        KeyBinding::new("enter", GroupExtensionToggle, Some(GROUP_EXTENSION_CONTEXT)),
        KeyBinding::new("space", GroupExtensionToggle, Some(GROUP_EXTENSION_CONTEXT)),
    ]
}

fn group_extension_row(
    id: impl Into<ElementId>,
    focus: &FocusHandle,
    icon: IconName,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    on: bool,
    change: impl Fn(&mut App) + Clone + 'static,
) -> AnyElement {
    let title = title.into();
    let keyboard_change = change.clone();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Switch)
        .aria_label(title.clone())
        .aria_toggled(if on { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False })
        .track_focus(focus)
        .w_full()
        .min_h(px(40.))
        .px(px(8.))
        .py(px(5.))
        .gap(px(10.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(color(theme::HOVER)))
        .focus_visible(|row| row.bg(color(theme::HOVER)).border_1().border_color(color(theme::ACCENT_TEXT)))
        .child(Icon::new(icon).size(px(15.)).text_color(color(theme::MUTED)))
        .child(v_flex().flex_1().min_w_0()
            .child(div().truncate().text_size(px(13.)).child(title))
            .child(div().mt(px(1.)).truncate().text_size(px(11.5)).text_color(color(theme::FAINT)).child(detail.into())))
        .child(div().relative().flex_none().w(px(26.)).h(px(16.)).rounded(px(8.))
            .bg(color(if on { theme::ACCENT } else { theme::SWITCH_OFF }))
            .child(div().absolute().top(px(2.)).left(px(if on { 12. } else { 2. }))
                .size(px(12.)).rounded_full().bg(if on { color(0xffffff) } else { color(theme::SWITCH_KNOB) })))
        .on_click(move |_, _, cx| change(cx))
        .on_action(move |_: &GroupExtensionToggle, _, cx| {
            cx.stop_propagation();
            keyboard_change(cx);
        })
        .into_any_element()
}

pub(crate) fn group_session_menu(session: &Entity<crate::session::Session>, show_label: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    let Ok(library) = Library::load(&root()) else { return div().into_any_element() };
    let state = session.read(cx);
    let project = super::canonical(state.project());
    let data = root();
    let knowledge_on = crate::plugins::has_service(&data, "knowledge");
    let selection = &state.extension_overrides;
    let mut bases = library.knowledge.iter()
        .filter(|base| knowledge_on && base.on && base.scope.includes(&project)
            && library.owner_active(base.owner.as_deref(), &project, &Default::default()))
        .cloned().collect::<Vec<_>>();
    if knowledge_on && library.history {
        bases.push(super::history::base(&data, &project));
    }
    let count = bases.iter().filter(|base| !selection.knowledge_off.contains(&base.id)).count()
        + usize::from(library.memory && !selection.memory_off)
        + library.mcp.iter().filter(|service| group_mcp_available(&library, &project, service)
            && selection.group_mcp_on.get(&service.name) == Some(&service.transport)).count();
    let pending = state.group.as_ref().is_some_and(|group| {
        group.extension_snapshot.group_mcp_on != selection.group_mcp_on
            || group.extension_snapshot.knowledge_off != selection.knowledge_off
            || group.extension_snapshot.memory_off != selection.memory_off
    });
    let binding = session.clone();
    let mcp_on = selection.group_mcp_on.clone();
    let focus = window.use_keyed_state(("group-extension-focus", session.entity_id().as_u64()), cx,
        |_, cx| cx.focus_handle().tab_index(0).tab_stop(false)).read(cx).clone();
    Popover::new("group-composer-extensions")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.))
        .appearance(false)
        .track_focus(&focus)
        .trigger(crate::widgets::Trigger::new(move |open| {
            h_flex()
                .id("group-extensions-trigger")
                .test_support()
                .role(Role::Button)
                .aria_label("这次对话可用的扩展")
                .aria_expanded(open)
                .tab_index(0)
                .h(px(28.)).px(px(7.)).gap(px(4.)).flex_none().rounded(px(8.))
                .cursor_pointer()
                .when(open, |trigger| trigger.bg(color(theme::HOVER)))
                .hover(|trigger| trigger.bg(color(theme::HOVER)))
                .text_size(px(12.)).text_color(color(theme::MUTED))
                .child(Icon::new(IconName::Grid2x2).size(px(14.)))
                .when(show_label, |trigger| trigger.child("扩展"))
                .child(div().id("group-extensions-count").test_support()
                    .when(pending, |count| count.text_color(color(theme::ACCENT_TEXT)))
                    .child(count.to_string()))
                .into_any_element()
        }))
        .content(move |_, window, cx| {
            let section = |title| div().px(px(8.)).pt(px(9.)).pb(px(4.))
                .text_size(px(11.5)).text_color(color(theme::FAINT)).child(title);
            let selection = binding.read(cx).extension_overrides.clone();
            let scroll = window.use_keyed_state("group-extensions-scroll", cx, |_, _| ScrollHandle::new()).read(cx).clone();
            let mut stops = Vec::new();
            let mut rows = 1;
            let mut stop = |window: &mut Window, cx: &mut App, row: Option<usize>| {
                let handle = window.use_keyed_state(("group-extension-stop", stops.len()), cx,
                    |_, cx| cx.focus_handle()).read(cx).clone();
                stops.push((handle.clone(), row));
                handle
            };
            let mut body = v_flex().id("group-extension-rows")
                .px(px(6.)).pt(px(4.)).pb(px(6.))
                .max_h(px(420.).min(window.viewport_size().height * 0.60))
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(h_flex().items_start().mx(px(8.)).mt(px(6.)).mb(px(2.)).px(px(10.)).py(px(8.))
                    .gap(px(7.)).rounded(px(8.)).bg(color(theme::Tone::new(0x2b2e31, 0xf6f7fa)))
                    .child(Icon::new(IconName::Lock).size(px(13.)).mt(px(2.)).text_color(color(theme::SLATE)))
                    .child(div().min_w_0().text_size(px(12.)).line_height(relative(1.55))
                        .text_color(color(theme::MUTED))
                        .child(if knowledge_on {
                            "群聊可查知识库、以前的对话和记忆。MCP 服务默认关闭，可为本群聊手动开启；写工具和技能不开放。"
                        } else {
                            "知识库插件已关闭。MCP 服务默认关闭，可为本群聊手动开启；写工具和技能不开放。"
                        })));
            let services = library.mcp.iter().filter(|service| group_mcp_available(&library, &project, service));
            if services.clone().next().is_some() {
                rows += 1;
                body = body.child(section("手动开启只读 MCP")).children(services.map(|service| {
                    let focus = stop(window, cx, Some(rows));
                    rows += 1;
                    let name = service.name.clone();
                    let transport = service.transport.clone();
                    let binding = binding.clone();
                    group_extension_row(
                        format!("group-extension-mcp-{name}"), &focus, IconName::Server, name.clone(),
                        "只开放已启用的只读工具", mcp_on.get(&name) == Some(&transport),
                        move |cx| binding.update(cx, |state, cx| {
                            if state.group.is_none() { return; }
                            let project = super::canonical(state.project());
                            let grants = &mut state.extension_overrides.group_mcp_on;
                            if grants.get(&name) == Some(&transport) {
                                grants.remove(&name);
                            } else if Library::load(&root()).is_ok_and(|lib| lib.mcp.iter().any(|service|
                                service.name == name && service.transport == transport && group_mcp_available(&lib, &project, service))) {
                                grants.insert(name.clone(), transport.clone());
                            }
                            state.extension_overrides_changed(cx);
                        }),
                    )
                }));
            }
            rows += 1;
            body = body.when(knowledge_on, |body| body.child(section("知识库"))).children(bases.iter().map(|base| {
                let focus = stop(window, cx, Some(rows));
                rows += 1;
                let is_history = base.id.starts_with("history-") && library.history;
                let detail = if is_history { "只检索本项目".into() } else {
                    knowledge::summary(&data, &base.id).ok().flatten().map_or_else(
                        || "尚未建索引".into(),
                        |summary| format!("{} 个文件 · {}", summary.files, if summary.semantic && library.embedding.enabled() { "全文 + 语义" } else { "全文" }),
                    )
                };
                let id = base.id.clone();
                let binding = binding.clone();
                group_extension_row(
                    format!("group-extension-base-{id}"),
                    &focus,
                    if is_history { IconName::MessageSquare } else { IconName::FileText },
                    base.name.clone(), detail, !selection.knowledge_off.contains(&id),
                    move |cx| binding.update(cx, |state, cx| {
                        let off = &mut state.extension_overrides.knowledge_off;
                        if !off.remove(&id) { off.insert(id.clone()); }
                        state.extension_overrides_changed(cx);
                    }),
                )
            }));
            if library.memory {
                let focus = stop(window, cx, Some(rows + 1));
                let binding = binding.clone();
                body = body.child(section("记忆")).child(group_extension_row(
                    "group-extension-memory", &focus, IconName::Brain, "记忆", "带入已确认条目，其余按需查",
                    !selection.memory_off, move |cx| binding.update(cx, |state, cx| {
                        state.extension_overrides.memory_off = !state.extension_overrides.memory_off;
                        state.extension_overrides_changed(cx);
                    }),
                ));
            }
            let manage_focus = stop(window, cx, None);
            let stops = std::rc::Rc::new(stops);
            let step = |direction: isize| {
                let (stops, scroll) = (stops.clone(), scroll.clone());
                move |window: &mut Window, cx: &mut App| {
                    let next = stops.iter().position(|(handle, _)| handle.is_focused(window)).map_or_else(
                        || if direction > 0 { 0 } else { stops.len() - 1 },
                        |index| (index as isize + direction).rem_euclid(stops.len() as isize) as usize,
                    );
                    let (focus, row) = &stops[next];
                    focus.focus(window, cx);
                    if let Some(row) = row
                        && let Some(bounds) = scroll.bounds_for_item(*row)
                        && (bounds.top() < scroll.bounds().top() || bounds.bottom() > scroll.bounds().bottom()) {
                        scroll.scroll_to_item(*row);
                    }
                    cx.stop_propagation();
                }
            };
            let (previous, next) = (step(-1), step(1));
            let manage = |window: &mut Window, cx: &mut App| {
                Workspace::with_global(window, cx, |workspace, window, cx| {
                    workspace.show_settings(SettingsTab::Mcp, window, cx)
                });
            };
            let width = px(340.).min(window.viewport_size().width - px(16.));
            v_flex()
                .id("group-extensions-panel")
                .test_support()
                .track_focus(&focus)
                .key_context(GROUP_EXTENSION_CONTEXT)
                .on_action(move |_: &GroupExtensionPrevious, window, cx| previous(window, cx))
                .on_action(move |_: &GroupExtensionNext, window, cx| next(window, cx))
                .rounded(px(12.))
                .overflow_hidden()
                .border_1().border_color(color(theme::MENU_BORDER))
                .bg(color(theme::MENU)).shadow_lg()
                .child(v_flex().px(px(14.)).pt(px(12.)).pb(px(10.)).gap(px(3.))
                    .border_b_1().border_color(color(theme::MENU_BORDER))
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child("这次对话可用的扩展"))
                    .child(div().text_size(px(12.)).text_color(color(theme::FAINT))
                        .child("群聊成员只读 · 授权不带到群聊、自动化和交接")))
                .child(body)
                .child(h_flex().px(px(14.)).py(px(9.)).gap(px(8.))
                    .border_t_1().border_color(color(theme::MENU_BORDER))
                    .child(div().id("group-extension-feedback").test_support().flex_1().text_size(px(12.))
                        .text_color(color(theme::FAINT))
                        .child(if pending { "改动从下一条消息起生效" } else { "按项目默认开启" }))
                    .child(action("manage-group-extensions", Some(IconName::Settings), "管理扩展", false)
                        .track_focus(&manage_focus)
                        .h(px(22.)).px(px(6.))
                        .on_click(move |_, window, cx| manage(window, cx))
                        .on_action(move |_: &GroupExtensionToggle, window, cx| manage(window, cx))))
                .with_animation("group-extensions-in", Animation::new(std::time::Duration::from_millis(160))
                    .with_easing(|t| crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.])),
                    move |panel, t| panel.w(width * (0.96 + 0.04 * t)).relative().top(px(4. * (1. - t))).opacity(t))
                .into_any_element()
        })
        .into_any_element()
}

pub(crate) use conversation::session_menu;

pub(crate) fn show_page_permissions(workspace: &mut Workspace, id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    workspace.plugin_pages_expanded.insert(id.into());
    navigation::show(workspace, SettingsTab::Plugins, id.into(), window, cx);
}

#[derive(Clone)]
enum FormKind {
    Plugin,
    ProjectReview(project_ui::ReviewItem),
    UpdatePlugin(super::Plugin),
    RollbackPlugin(super::Plugin),
    UninstallPlugin(super::Plugin),
    RevokeRule(super::mcp_rules::Rule),
    ClaudeHooks(super::Plugin),
    PluginConfirm(Arc<std::sync::Mutex<Option<catalog::PluginDraft>>>),
    WorkerConfirm(Arc<std::sync::Mutex<Option<catalog::PluginDraft>>>, bool),
    WorkerSidebar(super::Plugin, dolina_plugin_api::ui::View),
    MarketPreview(Arc<catalog::MarketCatalog>, usize),
    NewMarket,
    Mcp {
        name: String,
        transport: String,
    },
    McpClient(super::Mcp),
    McpAuto(super::Mcp),
    Probe(super::Mcp),
    McpWrite(super::Mcp),
    McpTools(String, Vec<bridge::ToolSummary>),
    Registry,
    RegistryRows(Vec<(String, String, Transport)>),
    Skill,
    SkillMarket,
    SkillRows(Vec<catalog::SkillSearch>),
    SkillConfirm(catalog::SkillSearch),
    GitSkillConfirm(Arc<catalog::GitSkillDraft>),
    Knowledge,
    Reindex(Base),
    History(bool),
    SearchKnowledge,
    KnowledgeResults(Vec<knowledge::Hit>),
    Report(&'static str, Vec<String>),
}

impl FormKind {
    fn title(&self) -> &'static str {
        match self {
            Self::Plugin => "安装插件",
            Self::ProjectReview(item) => if item.mcp { "审核项目 MCP" } else { "审核项目技能" },
            Self::UpdatePlugin(_) => "检查插件更新",
            Self::RollbackPlugin(_) => "回退插件",
            Self::UninstallPlugin(_) => "卸载插件",
            Self::RevokeRule(_) => "撤回项目批准",
            Self::ClaudeHooks(_) => "打开对话钩子",
            Self::PluginConfirm(_) => "确认安装插件",
            Self::WorkerConfirm(_, false) => "安装本地代码插件前，确认权限",
            Self::WorkerConfirm(_, true) => "更新插件前，核对新增权限",
            Self::WorkerSidebar(..) => "显示插件页面入口？",
            Self::MarketPreview(..) => "读取插件清单",
            Self::NewMarket => "添加市场",
            Self::McpClient(_) => "更换 OAuth 客户端",
            Self::McpAuto(_) => "改回自动注册",
            Self::Mcp { .. } => "添加 MCP 服务",
            Self::Probe(_) => "查看 MCP 工具",
            Self::McpWrite(_) => "MCP 写操作权限",
            Self::McpTools(..) => "MCP 工具和最近调用",
            Self::Registry | Self::RegistryRows(_) => "MCP 官方注册表",
            Self::Skill | Self::GitSkillConfirm(_) => "添加技能",
            Self::SkillMarket | Self::SkillRows(_) | Self::SkillConfirm(_) => "从 skills.sh 找",
            Self::Knowledge => "新建知识库",
            Self::Reindex(_) => "重建索引",
            Self::History(_) => "以前的对话",
            Self::SearchKnowledge | Self::KnowledgeResults(_) => "检索知识库",
            Self::Report(title, _) => title,
        }
    }

    fn fields(&self) -> Vec<(&'static str, &'static str, String)> {
        let field = |label, hint| (label, hint, String::new());
        let scope = || {
            field(
                "只在这个项目使用（可选）",
                "留空为所有项目，或填项目绝对路径",
            )
        };
        match self {
            Self::Plugin => vec![field(
                "来源",
                "插件包、文件夹路径或 Git 地址",
            )],
            Self::NewMarket => vec![
                field("名称", "团队市场"),
                field("Git 地址", "https://github.com/owner/repo"),
            ],
            Self::Registry | Self::SkillMarket | Self::SearchKnowledge => {
                vec![field("搜索", "输入关键词")]
            }
            Self::Skill => vec![field("从哪里加", "技能文件夹、HTTPS Git 地址或 owner/repo@技能名"), scope()],
            Self::Knowledge => vec![
                field("名称", "如 接口文档"),
                field(
                    "资料文件夹或网页",
                    "文件夹绝对路径，或不带凭据的 HTTPS 网页",
                ),
                scope(),
            ],
            _ => vec![],
        }
    }

    fn submit_label(&self) -> Option<&'static str> {
        Some(match self {
            Self::Plugin => "检查安装清单",
            Self::ProjectReview(_) => "确认启用",
            Self::UpdatePlugin(_) => "检查来源",
            Self::RollbackPlugin(_) => "查看上一版清单",
            Self::UninstallPlugin(_) => "卸载插件",
            Self::RevokeRule(_) => "撤回批准",
            Self::ClaudeHooks(_) => "打开对话钩子",
            Self::PluginConfirm(_) => "确认安装",
            Self::WorkerConfirm(_, false) => "确认安装",
            Self::WorkerConfirm(_, true) => "确认更新",
            Self::WorkerSidebar(..) => "允许显示",
            Self::NewMarket => "添加市场",
            Self::Probe(_) => "测试并读取工具",
            Self::McpWrite(server) if server.ask_writes => "关闭写操作",
            Self::McpWrite(_) => "允许逐次申请",
            Self::Registry | Self::SkillMarket | Self::SearchKnowledge => "搜索",
            Self::Skill => "添加技能",
            Self::SkillConfirm(_) | Self::GitSkillConfirm(_) => "复制并安装",
            Self::Knowledge | Self::Reindex(_) => "建立索引",
            Self::History(false) => "启用项目内对话检索",
            Self::History(true) => "关闭项目内对话检索",
            Self::MarketPreview(..) => "重试",
            _ => return None,
        })
    }

    fn picker(&self) -> Option<usize> {
        match self {
            Self::Plugin | Self::Skill => Some(0),
            Self::Knowledge => Some(1),
            _ => None,
        }
    }
}

struct Form {
    kind: FormKind,
    fields: Vec<(&'static str, Entity<InputState>)>,
    focus: FocusHandle,
    busy: bool,
    error: Option<String>,
    copy: bool,
    canceled: Arc<AtomicBool>,
    oauth_waiting: bool,
    worker_consent: catalog::WorkerConsent,
    claude_ack: bool,
    review_stops: [FocusHandle;3],
    review_scroll: ScrollHandle,
}

impl Drop for Form {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
    }
}
fn with_workspace(window: &mut Window, cx: &mut App) {
    Workspace::with_global(window, cx, |_, _, cx| cx.notify());
}

fn open(kind: FormKind, window: &mut Window, cx: &mut App) {
    if matches!(kind, FormKind::Mcp { .. } | FormKind::McpClient(_) | FormKind::McpAuto(_)) {
        Workspace::with_global(window, cx, move |workspace, window, cx| mcp_dialog::open(kind, workspace.project_choices(), window, cx));
        return;
    }
    let preview = matches!(kind, FormKind::MarketPreview(..)) || matches!(&kind, FormKind::UpdatePlugin(plugin) if plugin.worker.is_some() || plugin.desktop.is_some());
    let uninstall = matches!(kind, FormKind::UninstallPlugin(_) | FormKind::RevokeRule(_));
    let project = matches!(kind, FormKind::ProjectReview(_));
    let worker = matches!(kind, FormKind::WorkerConfirm(..) | FormKind::WorkerSidebar(..));
    if let FormKind::WorkerConfirm(draft, false) = &kind
        && let Some(project) = Workspace::active_sidebar_project(cx)
        && let Ok(mut draft) = draft.lock()
        && let Some(draft) = draft.as_mut()
        && draft.plugin.worker.as_ref().is_some_and(|worker| !worker.manifest.contributes.views.is_empty())
    {
        draft.plugin.scope = super::PluginScope::Project { root: project };
    }
    let claude = matches!(&kind, FormKind::ClaudeHooks(_)) || matches!(&kind, FormKind::PluginConfirm(draft)
        if draft.lock().ok().and_then(|guard| guard.as_ref().map(|draft| claude_ui::is_claude(&draft.plugin) || draft.needs_service_review())).unwrap_or(false));
    let view = cx.new(|cx| Form {
        fields: kind
            .fields()
            .into_iter()
            .map(|(label, placeholder, value)| {
                (
                    label,
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(placeholder)
                            .default_value(value)
                            .masked(label == "密钥值（可选）")
                    }),
                )
            })
            .collect(),
        worker_consent: worker_ui::initial_consent(&kind),
        claude_ack: false,
        review_stops: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
        review_scroll: ScrollHandle::new(),
        kind,
        focus: cx.focus_handle(),
        busy: false,
        error: None,
        copy: false,
        canceled: Arc::new(AtomicBool::new(false)),
        oauth_waiting: false,
    });
    let focus = view.read(cx).focus.clone();
    let dialog_view = view.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let width = f32::from(window.viewport_size().width);
        dialog
            .centered()
            .width(px((width - 24.).clamp(260., if uninstall || project || worker || claude { 580. } else { 660. })))
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .bg(color(theme::DIALOG))
            .rounded(px(16.))
            .p(px(if project || worker || claude { 0. } else { 22. }))
            .child(dialog_view.clone())
    });
    window.defer(cx, move |window, cx| {
        window.focus(&focus, cx);
        if preview {
            view.update(cx, |form, cx| form.go(window, cx));
        }
    });
}

pub(crate) fn show_citations(hits: Vec<knowledge::Hit>, window: &mut Window, cx: &mut App) {
    open(FormKind::KnowledgeResults(hits), window, cx);
}

enum Outcome {
    Done,
    ProjectApproved,
    Uninstalled(String),
    Revoked(String),
    WorkerSaved(String, bool, bool),
    Next(FormKind),
    Authorize(Box<(oauth::Pending, McpTest)>),
    Tested(Box<TestedMcp>),
}

struct TestedMcp {
    test: McpTest,
    tools: Vec<bridge::ToolSummary>,
    credential: Option<(oauth::Credential,bool)>,
}

enum McpTest {
    Add { name: String, transport: Transport, scope: Scope, secrets: Vec<(String,String)>,
        oauth_client: Option<(oauth::OAuthClient, Option<String>)> },
    Existing(super::Mcp),
}

impl McpTest {
    fn config(&self) -> (&str, &Transport, &Scope) {
        match self {
            Self::Add { name, transport, scope, .. } => (name, transport, scope),
            Self::Existing(server) => (&server.name, &server.transport, &server.scope),
        }
    }

    fn oauth_client(&self) -> Option<&oauth::OAuthClient> {
        match self {
            Self::Add { oauth_client, .. } => oauth_client.as_ref().map(|(config, _)| config),
            Self::Existing(server) => server.oauth_client.as_ref(),
        }
    }

    fn run(self, data: &Path) -> Result<Outcome> {
        let (_, transport, scope) = self.config();
        let has_key = match &self { Self::Add { secrets, .. } => !secrets.is_empty(), Self::Existing(server) => server.secret_name.is_some() };
        let cwd = match scope {
            Scope::All => data,
            Scope::Project { root } => root,
        };
        std::fs::create_dir_all(cwd).map_err(err)?;
        let paths = crate::model_config::Paths::detect();
        if has_key && !paths.keychain {
            return Err("当前环境不能使用 macOS 钥匙串；不会把密钥存成明文".into());
        }
        let tools = match &self {
            Self::Existing(server) => bridge::probe_saved(data, server, cwd),
            Self::Add { secrets, .. } => bridge::probe_fields(transport, cwd, secrets),
        };
        match tools {
            Ok(tools) => self.tested(data, tools, None, &AtomicBool::new(false)),
            Err(error) if error == oauth::LOGIN_REQUIRED && !has_key
                && let Transport::Http { url } = transport => {
                if !paths.keychain {
                    return Err("OAuth 登录需要 macOS 钥匙串；不会把令牌存成明文".into());
                }
                if matches!(&self, Self::Add { name, .. } if Library::load(data)?.mcp.iter().any(|item| item.name == *name)) {
                    return Err("已有同名 MCP 服务，请在该服务的「查看工具」中重新登录".into());
                }
                let client_secret = match &self {
                    Self::Existing(server) => oauth::Binding::new(data, &server.name, url, self.oauth_client())?.secret()?,
                    Self::Add { oauth_client, .. } => oauth_client.as_ref().and_then(|(_, secret)| secret.clone()),
                };
                let pending = match oauth::prepare(url, self.oauth_client(), client_secret) {
                    Err(error) if error == oauth::NEEDS_CLIENT && let Self::Existing(server) = &self => {
                        let server = Library::update(data, |library| {
                            let live = library.mcp.iter_mut().find(|item| **item == *server).ok_or("服务配置已变化")?;
                            live.options.dynamic_registration = Some(false);
                            Ok(live.clone())
                        })?;
                        return Ok(Outcome::Next(FormKind::McpClient(server)));
                    }
                    result => result?,
                };
                Ok(Outcome::Authorize(Box::new((pending, self))))
            }
            Err(error) => Err(error),
        }
    }

    fn finish(self, pending: oauth::Pending, canceled: &AtomicBool) -> Result<Outcome> {
        let data = root();
        let (_, transport, scope) = self.config();
        let dynamic = pending.dynamic_registration;
        let credential = pending.finish(canceled)?;
        let header = credential.header();
        let cwd = match scope {
            Scope::All => &data,
            Scope::Project { root } => root,
        };
        if canceled.load(Ordering::Acquire) { return Err("OAuth 登录已取消".into()); }
        let tools = bridge::probe(transport, cwd, Some(("Authorization", &header)))?;
        if canceled.load(Ordering::Acquire) { return Err("OAuth 登录已取消".into()); }
        self.tested(&data, tools, Some((credential, dynamic)), canceled)
    }

    fn tested(self, data: &Path, tools: Vec<bridge::ToolSummary>, credential: Option<(oauth::Credential,bool)>, canceled: &AtomicBool) -> Result<Outcome> {
        if matches!(self, Self::Add { .. }) {
            Ok(Outcome::Tested(Box::new(TestedMcp { test: self, tools, credential })))
        } else {
            self.save(data, tools, credential, None, canceled)
        }
    }

    fn save(self, data: &Path, tools: Vec<bridge::ToolSummary>, oauth: Option<(oauth::Credential,bool)>, selection: Option<(super::McpOptions,std::collections::BTreeSet<String>)>, canceled: &AtomicBool) -> Result<Outcome> {
        let (name, transport, _) = self.config();
        let name = name.to_owned();
        let binding = match transport {
            Transport::Http { url } if oauth.is_some() || self.oauth_client().is_some() => {
                Some(oauth::Binding::new(data, &name, url, self.oauth_client())?)
            }
            _ => None,
        };
        let paths = crate::model_config::Paths::detect();
        let mut written = None;
        let mut added_oauth = false;
        let mut added_client = false;
        let result = Library::update(data, |state| {
            let entry = match self {
                Self::Add { transport, scope, secrets, oauth_client, .. } => {
                    state.add_mcp(&name, transport)?;
                    let entry = state.mcp.last_mut().ok_or("未添加 MCP 服务")?;
                    entry.scope = scope;
                    if let Some((options,blocked)) = selection { entry.options = options; entry.blocked = blocked; }
                    if let Some((config, supplied)) = oauth_client {
                        binding.as_ref().ok_or("OAuth 客户端需要 HTTP 服务")?.store_secret(supplied.as_deref())?;
                        entry.oauth_client = Some(config);
                        added_client = true;
                    }
                    if !secrets.is_empty() {
                        let id = format!("mcp.{}.headers.{}", name, super::approval::token()?);
                        let value = serde_json::to_string(&secrets).map_err(err)?;
                        crate::model_config::keychain_set_hidden(&paths, &id, &value).map_err(|_| "写入 macOS 钥匙串失败")?;
                        entry.options.secret_bundle = Some(id.clone());
                        entry.secret_name = Some(secrets[0].0.clone());
                        written = Some(id);
                    }
                    entry
                }
                Self::Existing(server) => state.mcp.iter_mut().find(|item| item.name == server.name
                    && item.transport == server.transport && item.owner == server.owner
                    && item.scope == server.scope && item.secret_name == server.secret_name && item.oauth_client == server.oauth_client)
                    .ok_or("服务在测试期间已变化")?,
            };
            if canceled.load(Ordering::Acquire) { return Err("操作已取消".into()); }
            if let (Some(binding), Some((credential, dynamic))) = (&binding, oauth) {
                if canceled.load(Ordering::Acquire) { return Err("OAuth 登录已取消".into()); }
                binding.save(credential)?;
                entry.options.dynamic_registration = Some(dynamic);
                entry.options.relogin = None;
                added_oauth = true;
            }
            entry.allowed = Some(tools.iter().map(|tool| tool.name.clone()).collect());
            Ok(())
        });
        if added_oauth { bridge::retire_http(data, &name); }
        if let Err(error) = result {
            if let Some(id) = written {
                crate::model_config::keychain_delete(&paths, &id);
            }
            if let Some(binding) = binding {
                if added_client { binding.remove(); }
                else if added_oauth { binding.forget(); }
            }
            return Err(error);
        }
        Ok(Outcome::Next(FormKind::McpTools(name, tools)))
    }
}

fn scope(path: &str) -> Result<Scope> {
    if path.is_empty() {
        return Ok(Scope::All);
    }
    let path = Path::new(path);
    if !path.is_absolute() || !path.is_dir() {
        return Err("请输入存在的项目绝对路径".into());
    }
    Ok(Scope::Project {
        root: path.canonicalize().map_err(err)?,
    })
}

const DESKTOP_WARNING: &str = "此插件的原生扩展会在 Dolina 进程内运行，拥有与应用相同的权限，可访问应用能读取的文件和数据。请只安装你信任的版本。";

fn execute(kind: FormKind, values: &[String], copy: bool, review_ack: bool) -> Result<Outcome> {
    use FormKind::*;
    let root = root();
    let value = |index| values.get(index).map_or("", |value: &String| value.trim());
    let next = match kind {
        Plugin => worker_ui::review(&root, catalog::plugin_source(value(0))?)?,
        UpdatePlugin(plugin) => {
            let Some(draft) = catalog::check_update(&root, &plugin)? else {
                return Ok(Outcome::Next(Report("插件已是最新版本", vec![plugin.name])));
            };
            if plugin.sha.is_some() && plugin.sha == draft.plugin.sha
                || plugin.desktop.is_some() && plugin.desktop == draft.desktop
                || matches!((&plugin.worker, &draft.plugin.worker), (Some(a), Some(b)) if a.digest == b.digest) {
                Report("插件已是最新版本", vec![plugin.name])
            } else {
                worker_ui::review(&root, draft)?
            }
        }
        RollbackPlugin(plugin) => worker_ui::review(&root, catalog::rollback_source(&plugin)?)?,
        UninstallPlugin(plugin) => {
            catalog::uninstall_plugin(&root, &plugin)?;
            return Ok(Outcome::Uninstalled(plugin.name));
        }
        RevokeRule(rule) => {
            rule.revoke(&root)?;
            return Ok(Outcome::Revoked(format!(
                "已撤回 {} 在 {} 的批准",
                rule.tool,
                crate::store::project_name(&rule.project)
            )));
        }
        ProjectReview(item) => {
            super::project_sources::approve(&root, &item.receipt)?;
            return Ok(Outcome::ProjectApproved);
        }
        ClaudeHooks(plugin) => {
            super::claude_plugin::set_hooks(&root, &plugin, true)?;
            return Ok(Outcome::Done);
        }
        PluginConfirm(draft) => {
            let mut draft = draft
                .lock()
                .map_err(err)?
                .take()
                .ok_or("安装清单已用过，请重新预览")?;
            let library=Library::load(&root)?;
            if !library.plugins.iter().any(|old|old.id==draft.plugin.id) {
                let declarations=draft.plugin.declarations.clone();
                for server in &mut draft.mcp {
                    let tools=declarations.tool_names(&server.name);
                    if !tools.is_empty() { server.ask_writes=true; server.allowed=Some(tools); }
                }
            }
            catalog::install_reviewed_plugin(&root, draft, review_ack)?;
            return Ok(Outcome::Done);
        }
        MarketPreview(catalog, index) => worker_ui::review(&root, catalog.inspect(index)?)?,
        NewMarket => {
            let market = catalog::new_market(value(0), value(1))?;
            Library::update(&root, |state| {
                if state.markets.iter().any(|item| {
                    item.url.trim_end_matches(".git") == market.url.trim_end_matches(".git")
                }) {
                    return Err("该市场已经存在".into());
                }
                state.markets.push(market);
                Ok(())
            })?;
            return Ok(Outcome::Done);
        }
        Mcp { .. } | McpClient(_) | McpAuto(_) => return Err("请重新打开 MCP 设置".into()),
        Probe(server) => return McpTest::Existing(server).run(&root),
        McpWrite(server) => {
            Library::update(&root, |state| {
                let entry = state
                    .mcp
                    .iter_mut()
                    .find(|item| item.name == server.name && item.transport == server.transport)
                    .ok_or("服务配置已变化")?;
                entry.ask_writes = !server.ask_writes;
                Ok(())
            })?;
            return Ok(Outcome::Done);
        }
        Registry => {
            if value(0).is_empty() {
                return Err("请先输入关键词".into());
            }
            RegistryRows(catalog::registry(value(0))?)
        }
        Skill => {
            let input = value(0);
            if input.is_empty() {
                return Err("请先填一个技能文件夹或 Git 地址".into());
            }
            let dir = PathBuf::from(input);
            let scope = scope(value(1))?;
            if dir.is_absolute() {
                catalog::add_skill(&root, &dir, copy, scope)?;
                return Ok(Outcome::Done);
            }
            GitSkillConfirm(Arc::new(catalog::inspect_git_skill_source(input, scope)?))
        }
        GitSkillConfirm(draft) => {
            draft.install(&root)?;
            return Ok(Outcome::Done);
        }
        SkillMarket => SkillRows(catalog::search_skills(value(0))?),
        SkillConfirm(item) => {
            catalog::install_market_skill(&root, &item)?;
            return Ok(Outcome::Done);
        }
        Knowledge => {
            let name = value(0);
            if name.is_empty() {
                return Err("填写知识库名称".into());
            }
            std::fs::create_dir_all(root.join("kb")).map_err(err)?;
            let id = tempfile::Builder::new()
                .prefix("kb-")
                .tempfile_in(root.join("kb"))
                .map_err(err)?;
            let base_id = id
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("知识库 ID 不合法")?
                .to_owned();
            let source = value(1);
            let (dir, web) = if source.starts_with("https://") {
                let dir = root.join("kb/web").join(&base_id);
                let url = super::sources::capture_web(source, &dir)?;
                (dir, Some(url))
            } else {
                let dir = Path::new(source);
                if !dir.is_absolute() || !dir.is_dir() {
                    return Err("选择有效的资料文件夹或输入 HTTPS 网页".into());
                }
                (dir.canonicalize().map_err(err)?, None)
            };
            let base = Base {
                id: base_id.clone(),
                name: name.into(),
                dir,
                owner: None,
                scope: scope(value(2))?,
                on: true,
            };
            let summary = knowledge::index(&root, &base, Library::load(&root)?.embedding.enabled())?;
            Library::update(&root, |state| {
                state.knowledge.push(base);
                if let Some(url) = web {
                    state.knowledge_urls.insert(base_id, url);
                }
                Ok(())
            })?;
            Report(
                "知识库已建立",
                vec![format!(
                    "{} 个文件，{} 段，跳过 {} 个",
                    summary.files, summary.chunks, summary.skipped
                )],
            )
        }
        Reindex(base) => {
            let state = Library::load(&root)?;
            if let Some(url) = state.knowledge_urls.get(&base.id) {
                super::sources::capture_web(url, &base.dir)?;
            }
            let summary = knowledge::index(&root, &base, state.embedding.enabled())?;
            Report(
                "索引已更新",
                vec![format!(
                    "{} 个文件，{} 段，跳过 {} 个",
                    summary.files, summary.chunks, summary.skipped
                )],
            )
        }
        SearchKnowledge => KnowledgeResults(knowledge::search(&root, None, value(0), None, None)?),
        History(on) => {
            Library::update(&root, |state| {
                state.history = !on;
                Ok(())
            })?;
            if !on {
                super::history::refresh(&root)?;
            }
            return Ok(Outcome::Done);
        }
        FormKind::WorkerSidebar(plugin, view) => {
            catalog::set_worker_page(&root, &plugin, &view, true)?;
            return Ok(Outcome::Done);
        }
        _ => return Ok(Outcome::Done),
    };
    Ok(Outcome::Next(next))
}

impl Form {
    fn set_mcp_process(
        &mut self,
        server: &str,
        per_session: Option<bool>,
        idle: Option<u16>,
        cx: &mut Context<Self>,
    ) {
        self.error = Library::update(&root(), |state| {
            let item = state.mcp.iter_mut().find(|item| item.name == server)
                .ok_or("服务已移除")?;
            if !matches!(item.transport, Transport::Stdio { .. }) {
                return Err("此服务已不再使用本机命令".into());
            }
            if let Some(per_session) = per_session { item.per_session = per_session; }
            if let Some(idle) = idle { item.idle_minutes = idle; }
            Ok(())
        }).err();
        cx.notify();
    }

    fn mcp_process(&self, server: &super::Mcp, cx: &mut Context<Self>) -> AnyElement {
        let dialog = cx.entity().downgrade();
        let name = server.name.clone();
        let choices = [(5, "5 分钟"), (10, "10 分钟"), (30, "30 分钟"), (0, "一直开着")];
        let idle = server.idle_minutes;
        let label = choices.iter().find(|(value, _)| *value == idle).map_or("10 分钟", |(_, label)| *label);
        let idle_menu = Button::new("mcp-process-idle").outline().h(px(26.)).text_size(px(12.))
            .child(h_flex().gap(px(6.)).child(if idle == 0 { label.to_owned() } else { format!("{label}后关闭") })
                .child(Icon::new(IconName::ChevronDown).size(px(12.))))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu.label("空闲多久后关闭进程");
                for (value, label) in choices {
                    let dialog = dialog.clone();
                    let name = name.clone();
                    menu = menu.item(PopupMenuItem::element(move |_, _| div().child(label))
                        .accessibility_label(label).checked(idle == value)
                        .on_click(move |_, _, cx| {
                            let _ = dialog.update(cx, |this, cx| this.set_mcp_process(&name, None, Some(value), cx));
                        }));
                }
                menu
            });
        h_flex().id("mcp-process").test_support().flex_wrap().gap(px(8.)).p(px(8.))
            .child(paragraph("进程"))
            .child(h_flex().id("mcp-process-mode").role(Role::RadioGroup).aria_label("进程")
                .gap(px(2.)).p(px(2.)).rounded(px(9.)).border_1().border_color(color(theme::LINE))
                .children([(false, "同一项目共用"), (true, "每个对话单独启动")].into_iter().enumerate()
                    .map(|(index, (per_session, label))| {
                        let name = server.name.clone();
                        let key_name = name.clone();
                        let selected = server.per_session == per_session;
                        action(("mcp-process-mode", index), None, label, false)
                            .role(Role::RadioButton).aria_selected(selected)
                            .when(selected, |button| button.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                            .on_click(cx.listener(move |this, _, _, cx| this.set_mcp_process(&name, Some(per_session), None, cx)))
                            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                                    cx.stop_propagation();
                                    this.set_mcp_process(&key_name, Some(per_session), None, cx);
                                }
                            }))
                    })))
            .child(paragraph("空闲")).child(idle_menu)
            .into_any_element()
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.claude_ack
            && let FormKind::PluginConfirm(draft) = &self.kind
            && draft.lock().ok().is_some_and(|guard| guard.as_ref().is_some_and(|draft|
                (claude_ui::is_claude(&draft.plugin) && claude_ui::needs_ack(draft)) || draft.needs_service_review()))
        {
            return;
        }
        if matches!(self.kind, FormKind::WorkerConfirm(..)) {
            return self.confirm_worker(window, cx);
        }
        let values = self
            .fields
            .iter()
            .map(|(_, state)| state.read(cx).value().to_string())
            .collect::<Vec<_>>();
        let kind = self.kind.clone();
        let copy = self.copy;
        let review_ack = self.claude_ack;
        self.run(window, cx, move || execute(kind, &values, copy, review_ack));
    }

    fn run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<Outcome> + Send + 'static,
    ) {
        self.run_job(window, cx, Box::new(job));
    }

    fn run_job(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: Box<dyn FnOnce() -> Result<Outcome> + Send>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Outcome::Next(next)) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                        open(next, window, cx);
                    }
                    Ok(Outcome::Done) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                    }
                    Ok(Outcome::ProjectApproved) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                        window.push_notification("已启用，只对本项目的对话生效", cx);
                    }
                    Ok(Outcome::Uninstalled(name)) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                        window.push_notification(format!("已卸载「{name}」"), cx);
                    }
                    Ok(Outcome::Revoked(message)) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                        window.push_notification(message, cx);
                    }
                    Ok(Outcome::WorkerSaved(name, update, desktop)) => {
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                        let suffix = if desktop { "" } else { "，首次使用时才启动" };
                        window.push_notification(format!("已{}{name}{suffix}", if update { "更新" } else { "安装" }), cx);
                    }
                    Ok(Outcome::Tested(_)) => unreachable!("添加服务在独立弹窗中测试"),
                    Ok(Outcome::Authorize(flow)) => {
                        let (pending, test) = *flow;
                        this.oauth_waiting = true;
                        cx.open_url(pending.url());
                        let canceled = this.canceled.clone();
                        this.run_job(window, cx, Box::new(move || test.finish(pending, &canceled)));
                    }
                    Err(error) => {
                        this.oauth_waiting = false;
                        this.error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let plugin = matches!(self.kind, FormKind::Plugin);
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: plugin,
            directories: true,
            multiple: false,
            prompt: Some(if plugin { "选择插件包或文件夹" } else { "选择文件夹" }.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(path) = paths.first()
            {
                let value = path.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some((_, field)) = this.fields.get(index) {
                        field.update(cx, |field, cx| field.set_value(value, window, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn contents(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let note = |value: String| paragraph(value).p(px(8.)).into_any_element();
        match &self.kind {
            FormKind::PluginConfirm(draft) => {
                let Ok(draft) = draft.lock() else { return vec![note("无法读取安装清单".into())]; };
                let Some(draft) = draft.as_ref() else { return vec![note("清单已使用，请重新打开。".into())]; };
                let mut items = vec![note(format!("{} · {}", draft.plugin.name, draft.plugin.version))];
                if let Some(super::PluginSource::Market { market, .. }) = &draft.plugin.source {
                    items.push(note(format!("来自 {}", market.name)));
                }
                if let Some(sha) = &draft.plugin.sha { items.push(note(format!("提交：{sha}"))); }
                if let Ok(state) = Library::load(&root())
                    && let Some(installed) = state.plugins.iter().find(|item| item.id == draft.plugin.id)
                {
                    items.push(note(format!("将替换已安装的版本 {}。不确认将保留旧版本。", installed.version)));
                    for server in state.mcp.iter().filter(|item| item.owner.as_deref() == Some(installed.id.as_str())) {
                        if !draft.mcp.iter().any(|item| item.name == server.name && item.transport == server.transport) {
                            items.push(note(format!("旧版本 MCP {}：{}", server.name, server.transport.label())));
                        }
                    }
                }
                items.extend(draft.skills.iter().map(|item| note(format!("技能：{}", item.name))));
                items.extend(draft.knowledge.iter().map(|item| {
                    let url = draft.knowledge_urls.get(&item.id);
                    note(match url {
                        Some(url) => format!("知识库：{} · {}", item.name, url),
                        None => format!("知识库：{}", item.name),
                    })
                }));
                items.extend(draft.mcp.iter().map(|item| note(format!("MCP {}：{}", item.name, item.transport.label()))));
                let contributions = &draft.plugin.declarations;
                for page in crate::workspace::plugin_surface::page_reviews(&draft.plugin) {
                    items.extend(page.details.into_iter().map(note));
                }
                items.extend(contributions.commands.iter().map(|item| note(format!("命令：{}（只填草稿）", item.title))));
                items.extend(contributions.slash_commands.iter().map(|item| note(format!("斜杠命令：/{}", item.name))));
                items.extend(contributions.keybindings.iter().map(|item| note(format!("快捷键：{}", item.key))));
                if !contributions.menus.is_empty() {
                    items.push(note(format!("插件菜单入口：{} 项（选中后只填草稿）", contributions.menus.len())));
                }
                items.extend(contributions.settings.iter().map(|item| note(format!("设置：{}", item.title))));
                items.extend(contributions.agents.iter().map(|item| {
                    let line = std::iter::once(item.command.as_str()).chain(item.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
                    note(format!("Agent：{} · 在单聊里选它时会启动本机命令 {line}", item.name))
                }));
                items.extend(contributions.models.iter().map(|item| note(format!(
                    "服务商预设：{} · {} · {} 个模型（在「添加供应商」里由你确认保存）", item.name, item.base_url, item.models.len()))));
                items.extend(draft.ignored.iter().map(|item| note(format!("跳过：{item}"))));
                if !contributions.agents.is_empty() {
                    items.push(note("读取清单和安装都不会运行这些命令。只安装你信任的来源。".into()));
                }
                if draft.mcp.iter().any(|server| !matches!(server.transport, Transport::Plugin { .. })) {
                    items.push(note("确认安装即允许上述命令或网址在会话里连接。只安装你信任的来源。".into()));
                }
                items
            }
            FormKind::UpdatePlugin(plugin) => vec![note(format!("重新读取 {} 的安装来源，新版本需要先确认清单。", plugin.name))],
            FormKind::RollbackPlugin(plugin) => vec![note(format!("回退 {} 到上一份本机快照。先核对旧版清单，再明确确认安装。", plugin.name))],
            FormKind::ProjectReview(item) => {
                let block = |title: &str, content: String, detail: String| v_flex()
                    .gap(px(5.)).child(div().text_size(px(13.)).child(title.to_owned()))
                    .child(v_flex().p(px(10.)).gap(px(4.)).rounded(px(8.)).border_1().border_color(color(theme::LINE))
                        .child(div().text_size(px(13.)).child(content))
                        .child(paragraph(detail))).into_any_element();
                vec![
                    block("项目与来源", format!("{} · {}", item.project, item.receipt.name), item.path()),
                    block(if item.command { "会启动的命令" } else if item.mcp { "会访问的网址" } else { "技能说明" },
                        item.detail.clone(), if item.command { "工作目录：项目根目录".into() }
                        else if item.mcp { "使用只读工具，不从项目配置读取密钥。".into() }
                        else { format!("带 {} 个脚本 · 查看过来源后再交给 Agent", item.scripts) }),
                    paragraph(if item.mcp {
                        "确认后这个项目的对话可以连接该 MCP。审核不启动命令；来源变更会暂停，须重新审核。"
                    } else {
                        "确认后只对本项目的对话开放。不会运行脚本；技能文件变化会暂停，须重新审核。"
                    }).px(px(10.)).py(px(8.)).rounded(px(8.)).bg(theme::alpha(theme::ORANGE, 0.10)).into_any_element(),
                ]
            }
            FormKind::UninstallPlugin(_) => vec![
                h_flex().items_start().gap(px(8.)).px(px(11.)).py(px(9.))
                    .rounded(px(10.)).border_1().border_color(theme::alpha(theme::ORANGE, 0.25))
                    .bg(theme::alpha(theme::ORANGE, 0.08))
                    .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none().mt(px(2.))
                        .text_color(color(theme::ORANGE)))
                    .child(paragraph("会同时移除它带来的技能、MCP 服务、知识库、命令和插件设置。原始文件、安装来源和已有对话不会删除。")
                        .flex_1().min_w_0().text_color(color(theme::TEXT_2)))
                    .into_any_element()
            ],
            FormKind::Probe(server) => vec![note(format!("将连接 {}，仅执行 initialize 和 tools/list。", server.transport.label()))],
            FormKind::RevokeRule(rule) => {
                let project = crate::store::project_name(&rule.project);
                vec![paragraph(format!("以后在 {project} 里调用 {} · {} 会重新问你。已经执行过的调用不受影响。", rule.server, rule.tool))
                    .text_size(px(13.)).into_any_element()]
            }
            FormKind::McpWrite(server) => vec![note(if server.ask_writes {
                format!("关闭 {} 的写操作。等待中的申请即使确认也不会转发。", server.name)
            } else {
                format!("允许 {} 在单聊里申请写操作。默认逐次批准；只读模式、群聊和自动化不会因此获权。已添加过的服务请先重新读取完整工具清单。", server.name)
            })],
            FormKind::McpTools(name, tools) => {
                let library = Library::load(&root()).ok();
                let rules = library.as_ref().map(|state| state.mcp_write_rules.iter()
                    .filter(|rule| rule.server == *name).cloned().collect::<Vec<_>>()).unwrap_or_default();
                let service = library.and_then(|state| state.mcp.into_iter().find(|item| item.name == *name));
                let mut rows = Vec::new();
                if let Some(service) = service {
                    if matches!(service.transport, Transport::Stdio { .. }) {
                        rows.push(self.mcp_process(&service, cx));
                    }
                    for (index, summary) in tools.iter().enumerate() {
                        let tool = &summary.name;
                        let readonly = &summary.read_only;
                        let server = name.clone();
                        let tool_name = tool.clone();
                        let enabled = !service.blocked.contains(tool);
                        let mut controls = rules.iter().filter(|rule| rule.tool == *tool)
                            .map(|rule| rule_tag(crate::store::project_name(&rule.project))).collect::<Vec<_>>();
                        rows.push(row(None, tool.clone(), if *readonly { "只读" } else { "写操作 · 需要逐次批准" },
                            vec![], { controls.push(action(("mcp-tool-toggle", index), None, if enabled { "停用" } else { "启用" }, false)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let result = Library::update(&root(), |state| {
                                        let service = state.mcp.iter_mut().find(|item| item.name == server).ok_or("服务已移除")?;
                                        if !service.blocked.remove(&tool_name) { service.blocked.insert(tool_name.clone()); }
                                        Ok(())
                                    });
                                    this.error = result.err();
                                    cx.notify();
                                })).into_any_element()); controls }));
                    }
                }
                rows.push(note("最近调用（不记录参数）".into()));
                let calls = bridge::last_calls(&root(), name);
                if calls.is_empty() { rows.push(note("没有调用记录".into())); }
                else { rows.extend(calls.into_iter().map(note)); }
                rows
            }
            FormKind::RegistryRows(items) => items.iter().enumerate().map(|(index, (name, description, transport))| {
                let kind = FormKind::Mcp { name: name.clone(), transport: transport.label() };
                row(Some(IconName::Server), name.clone(), description.clone(), vec![], vec![
                    action(("registry-item", index), None, "选用", false).on_click(cx.listener(move |_, _, window, cx| {
                        window.close_dialog(cx);
                        open(kind.clone(), window, cx);
                    })).into_any_element()
                ])
            }).collect(),
            FormKind::SkillRows(items) => items.iter().enumerate().map(|(index, item)| {
                let item = item.clone();
                row(Some(IconName::WandSparkles), item.name.clone(), item.repo.clone(), vec![], vec![
                    action(("skill-result", index), None, "选用", false).on_click(cx.listener(move |_, _, window, cx| {
                        window.close_dialog(cx);
                        open(FormKind::SkillConfirm(item.clone()), window, cx);
                    })).into_any_element()
                ])
            }).collect(),
            FormKind::GitSkillConfirm(draft) => {
                let skill = &draft.skill;
                let mut rows = vec![note(format!("{} · {}", skill.name, skill.description))];
                if let Some(source) = &skill.source {
                    rows.push(note(format!("{} · {} · {}", source.repo, source.path, skill_update::short_sha(&source.sha))));
                }
                rows.push(note(format!("{} · 复制 SKILL.md 和配套文件。安装时不会运行脚本。", skill.scope.label())));
                rows
            }
            FormKind::SkillConfirm(item) => vec![note(format!("{}/{}：将复制 SKILL.md 和配套文件，不会运行其中的脚本。", item.repo, item.id))],
            FormKind::KnowledgeResults(hits) => hits.iter().map(|hit| row(Some(IconName::FileText),
                format!("{}:{}–{}", hit.path, hit.lines[0], hit.lines[1]), hit.text.clone(), vec![hit.base.clone()], vec![])).collect(),
            FormKind::Reindex(base) => vec![note(format!("重新读取 {}。建索引期间保留已经可以检索的旧版本。", base.dir.display()))],
            FormKind::History(false) => vec![note("在本机为以前的单聊建立索引。只在原项目的 Agent 会话内可检索；关闭后立即不再提供检索。".into())],
            FormKind::History(true) => vec![note("关闭后停止索引，Agent 无法读取以前的对话。原始聊天记录不受影响。".into())],
            FormKind::Report(_, values) => values.iter().cloned().map(note).collect(),
            _ => vec![],
        }
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if matches!(self.kind, FormKind::WorkerConfirm(..)) { return self.render_worker(window, cx); }
        if matches!(self.kind, FormKind::WorkerSidebar(..)) { return self.render_worker_sidebar(window, cx); }
        if let Some(claude) = self.render_claude(window, cx) { return claude; }
        let contents = self.contents(cx);
        let empty_contents = contents.is_empty();
        let kind = self.kind.clone();
        let uninstall = matches!(kind, FormKind::UninstallPlugin(_) | FormKind::RevokeRule(_));
        let project = match &kind {
            FormKind::ProjectReview(item) => Some(if item.mcp { IconName::Server } else { IconName::WandSparkles }),
            _ => None,
        };
        let busy = self.busy;
        v_flex()
            .id("extensions-form")
            .test_support()
            .track_focus(&self.focus)
            .gap(px(14.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter"
                    && (event.keystroke.modifiers.platform
                        || cfg!(not(target_os = "macos")) && event.keystroke.modifiers.control)
                    && this.kind.submit_label().is_some()
                    && !matches!(this.kind, FormKind::UninstallPlugin(_) | FormKind::RevokeRule(_) | FormKind::ProjectReview(_))
                {
                    cx.stop_propagation();
                    this.go(window, cx);
                }
            }))
            .child(
                h_flex().gap(px(8.))
                    .text_size(px(if project.is_some() { 15. } else { 16. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when_some(project, |title, icon| title.px(px(18.)).pt(px(18.)).child(Icon::new(icon).size(px(16.))))
                    .when(matches!(kind, FormKind::UninstallPlugin(_)), |title| title.child(Icon::new(IconName::Trash).size(px(16.))))
                    .when(matches!(kind, FormKind::RevokeRule(_)), |title| title.child(Icon::new(IconName::ShieldCheck).size(px(16.))))
                    .child(match &kind {
                        FormKind::UninstallPlugin(plugin) => format!("卸载插件「{}」？", plugin.name),
                        FormKind::RevokeRule(rule) => format!("撤回 {} 在 {} 的批准？", rule.tool, crate::store::project_name(&rule.project)),
                        _ => kind.title().to_owned(),
                    }),
            )
            .children(
                self.fields
                    .iter()
                    .enumerate()
                    .map(|(index, (label, state))| {
                        v_flex().gap(px(5.)).child(paragraph(*label)).child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .rounded(px(9.))
                                        .border_1()
                                        .border_color(color(theme::LINE))
                                        .bg(color(theme::DIALOG_FIELD))
                                        .child(
                                            Input::new(state).appearance(false).aria_label(*label),
                                        ),
                                )
                                .when(kind.picker() == Some(index), |row| {
                                    row.child(
                                        action(
                                            ("extension-pick", index),
                                            Some(IconName::Folder),
                                            if matches!(kind, FormKind::Plugin) { "选择插件包或文件夹" } else { "选择文件夹" },
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.pick(index, window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        )
                    }),
            )
            .when(matches!(kind, FormKind::Skill), |view| {
                view.child(
                    action(
                        "skill-copy",
                        None,
                        if self.copy {
                            "复制一份（点击改为链接）"
                        } else {
                            "链接原文件夹（点击改为复制）"
                        },
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy = !this.copy;
                        cx.notify();
                    })),
                )
            })
            .when(!contents.is_empty(), |view| {
                view.child(
                    v_flex()
                        .id("extensions-form-results")
                        .max_h(px(360.))
                        .overflow_y_scroll()
                        .when(project.is_some(), |body| body.px(px(18.)).gap(px(12.)).pb(px(2.)))
                        .children(contents),
                )
            })
            .when(
                matches!(
                    kind,
                    FormKind::RegistryRows(_)
                        | FormKind::SkillRows(_)
                        | FormKind::KnowledgeResults(_)
                        | FormKind::Report(_, _)
                ) && empty_contents,
                |view| view.child(paragraph("没有匹配的结果。")),
            )
            .when_some(self.error.clone(), |view, error| {
                view.child(paragraph(error).id("extension-form-error").test_support().text_color(color(theme::RED))
                    .when(project.is_some(), |row| row.px(px(18.))))
            })
            .when(busy, |view| view.child(paragraph(if self.oauth_waiting {
                "请在浏览器中完成 OAuth 登录，然后回到 Dolina。"
            } else {
                "正在处理，请稍候…"
            }).when(project.is_some(), |row| row.px(px(18.)))))
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .when(project.is_some(), |footer| footer.border_t_1().border_color(color(theme::LINE))
                        .px(px(18.)).pt(px(14.)).pb(px(16.)))
                    .child(
                        action("extension-form-close", None, if uninstall || project.is_some() { "取消" } else { "关闭" }, false)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.canceled.store(true, Ordering::Release);
                                window.close_dialog(cx)
                            }))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    this.canceled.store(true, Ordering::Release);
                                    window.close_dialog(cx);
                                }
                            })),
                    )
                    .when_some(kind.submit_label(), |row, label| {
                        row.child(
                            action("extension-form-submit", None, label, !uninstall)
                                .when(uninstall, |button| button
                                    .bg(theme::alpha(theme::RED, 0.14))
                                    .border_color(theme::alpha(theme::RED, 0.4))
                                    .text_color(color(theme::RED)))
                                .opacity(if busy { 0.5 } else { 1. })
                                .on_click(cx.listener(|this, _, window, cx| this.go(window, cx)))
                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        cx.stop_propagation();
                                        this.go(window, cx);
                                    }
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    #[ignore = "requires an isolated DOLINA_DATA_DIR, no model"]
    fn service_review_space_toggles_acknowledgment_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        std::fs::write(
            fixture.path().join("dolina-plugin.json"),
            r#"{
                "manifestVersion":1, "id":"sample.service", "name":"Sample",
                "api":"^1.4", "version":"1.0.0", "execution":"declarative",
                "contributes":{
                    "context":["project"],
                    "mcpServers":{"sample":{"command":"unused","args":[]}}
                }
            }"#,
        ).unwrap();
        let draft = catalog::read_plugin(fixture.path()).unwrap();
        assert!(draft.plugin.declarations.needs_service_review());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            cx.set_reduce_motion(true);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                window.defer(cx, move |window, cx| {
                    open(FormKind::PluginConfirm(Arc::new(std::sync::Mutex::new(Some(draft)))), window, cx);
                });
                cx.new(|_| Blank)
            }).unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert_ne!(window.find("claude-review-confirm").focused(), Some(true));
            assert_ne!(window.find("claude-review-cancel").focused(), Some(true));
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(window.find("claude-review-confirm").disabled(), Some(true));
            window.press("tab", cx);
            window.render_frame(cx);
            assert_eq!(window.find("service-install-ack").focused(), Some(true));
            for checked in [true, false] {
                window.press("space", cx);
                window.render_frame(cx);
                assert_eq!(window.find("service-install-ack").checked(), Some(checked));
                assert_eq!(window.find("claude-review-confirm").disabled() == Some(true), !checked);
            }
            window.press("escape", cx);
        });
    }

    #[gpui_kit::test]
    #[ignore = "requires an isolated DOLINA_DATA_DIR, no model"]
    fn claude_review_keeps_actions_unfocused_and_requires_ack(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join(".claude-plugin")).unwrap();
        std::fs::create_dir(fixture.path().join("commands")).unwrap();
        std::fs::write(fixture.path().join(".claude-plugin/plugin.json"), r#"{"name":"claude-review-qa"}"#).unwrap();
        std::fs::write(fixture.path().join("commands/review.md"), "Status: !`printf sample`").unwrap();
        let draft = catalog::read_plugin(fixture.path()).unwrap();
        assert!(claude_ui::needs_ack(&draft));
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            cx.set_reduce_motion(true);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                window.defer(cx, move |window, cx| {
                    open(FormKind::PluginConfirm(Arc::new(std::sync::Mutex::new(Some(draft)))), window, cx);
                });
                cx.new(|_| Blank)
            }).unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        for width in [1180., 480.] {
            visual.simulate_resize(gpui_kit::size(px(width), px(660.)));
            visual.update(|window, cx| {
                window.render_frame(cx);
                assert!(window.find("claude-review").visible());
                assert_ne!(window.find("claude-review-confirm").focused(), Some(true));
                assert_ne!(window.find("claude-review-cancel").focused(), Some(true));
                window.press("enter", cx);
                window.press("cmd-enter", cx);
                window.render_frame(cx);
                assert!(window.find("claude-review").visible());
                assert!(Library::load(&root()).unwrap().plugins.iter().all(|plugin| plugin.id != "claude-review-qa"));
            });
        }
        visual.update(|window, cx| {
            window.press("tab", cx);
            window.render_frame(cx);
            assert_eq!(window.find("claude-review-ack").focused(), Some(true));
            window.press("space", cx);
            window.render_frame(cx);
            assert!(window.try_find("claude-review-checked").is_some(), "空格没有勾选确认框");
            window.press("cmd-enter", cx);
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            visual.executor().advance_clock(std::time::Duration::from_millis(25));
            visual.run_until_parked();
            if Library::load(&root()).unwrap().plugins.iter().any(|plugin| plugin.id == "claude-review-qa") { break; }
            assert!(std::time::Instant::now() < until, "键盘确认没有完成安装");
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("claude-review").is_none());
        });
        assert!(Library::load(&root()).unwrap().plugins.iter().any(|plugin| plugin.id == "claude-review-qa"));
    }

    #[gpui_kit::test]
    fn uninstall_requires_explicit_confirmation(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let plugin = super::super::Plugin {
            desktop: None,
            id: "uninstalled-ui-fixture".into(),
            name: "卸载验收插件".into(),
            description: String::new(),
            version: "1".into(),
            dir: fixture.path().to_owned(),
            scope: Default::default(),
            on: true,
            source: None,
            sha: None,
            declarations: Default::default(),
            claude_commands: vec![], claude: Default::default(),
            worker: None,
        };
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                window.defer(cx, move |window, cx| {
                    open(FormKind::UninstallPlugin(plugin), window, cx);
                });
                cx.new(|_| Blank)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("extension-form-submit").visible());
            window.press("enter", cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("extension-form-error").is_none());
            window.click("extension-form-close", cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("extension-form-submit").is_none());
        });
    }
}
