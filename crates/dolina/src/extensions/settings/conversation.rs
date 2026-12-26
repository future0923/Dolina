use gpui_kit::component::input::InputEvent;

use super::*;
use crate::extensions::{self, PluginGrants, PluginScope};

#[derive(Clone)]
struct Block {
    why: &'static str,
    tab: SettingsTab,
    id: String,
    label: &'static str,
}

fn blocked(
    library: &Library,
    scope: &Scope,
    owner: Option<&str>,
    on: bool,
    project: &Path,
    grants: &PluginGrants,
    tab: SettingsTab,
    id: &str,
) -> Option<Block> {
    let here = |why, label| Block {
        why,
        tab,
        id: id.to_owned(),
        label,
    };
    if let Some(owner) = owner {
        let Some(plugin) = library.plugins.iter().find(|plugin| plugin.id == owner) else {
            return Some(here("来源插件已卸载", "去设置"));
        };
        let at_plugin = |why, label| Block {
            why,
            tab: SettingsTab::Plugins,
            id: owner.to_owned(),
            label,
        };
        if !plugin.on {
            return Some(at_plugin("来源插件未开启", "去开启"));
        }
        if matches!(&plugin.scope, PluginScope::Project { root } if root != project) {
            return Some(at_plugin("来源插件不在当前项目生效", "去设置"));
        }
        if plugin.scope == PluginScope::Manual && grants.get(owner) != Some(&plugin.dir) {
            return Some(at_plugin("请在本对话先开启来源插件", "去设置"));
        }
    }
    if !on {
        return Some(here("已在设置里停用", "去开启"));
    }
    (!scope.includes(project)).then(|| here("不在当前项目生效", "去设置"))
}

struct Panel {
    search: Entity<InputState>,
    own_open: bool,
    _input: gpui_kit::Subscription,
}

pub(super) fn compact_row(icon: IconName, title: String, detail: String, end: AnyElement) -> Div {
    h_flex()
        .min_h(px(40.))
        .px(px(8.))
        .py(px(5.))
        .gap(px(10.))
        .child(
            Icon::new(icon)
                .size(px(15.))
                .text_color(color(theme::MUTED)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(px(13.)).child(title))
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(color(theme::FAINT))
                        .child(detail),
                ),
        )
        .child(end)
}

pub(crate) fn session_menu(session: &Entity<crate::session::Session>, cx: &App) -> AnyElement {
    let binding = session.clone();
    let count = count_label(session, cx);
    Popover::new("composer-extensions")
        .anchor(Anchor::BottomLeft)
        .appearance(false)
        .trigger(crate::widgets::Trigger::new(move |open| {
            h_flex()
                .id("extensions-trigger")
                .test_support()
                .role(Role::Button)
                .aria_label("这次对话可用的扩展")
                .h(px(28.))
                .flex_none()
                .px(px(7.))
                .gap(px(4.))
                .rounded(px(8.))
                .text_size(px(12.))
                .text_color(color(if open {
                    theme::ACCENT_TEXT
                } else {
                    theme::MUTED
                }))
                .cursor_pointer()
                .hover(|button| button.bg(color(theme::HOVER)))
                .child(Icon::new(IconName::Puzzle).size(px(14.)))
                .child(count.clone())
                .into_any_element()
        }))
        .content(move |_, window, cx| {
            let Ok(library) = Library::load(&root()) else {
                return div().into_any_element();
            };
            let popover = cx.entity();
            let search_popover = popover.downgrade();
            let panel = window.use_keyed_state(
                (
                    "conversation-extension-filter",
                    binding.entity_id().as_u64(),
                ),
                cx,
                |window, cx| {
                    let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索扩展"));
                    let input_observer =
                        cx.subscribe(&search, move |_: &mut Panel, _, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::Change) {
                                let _ = search_popover.update(cx, |_, cx| cx.notify());
                            }
                        });
                    Panel {
                        search,
                        own_open: false,
                        _input: input_observer,
                    }
                },
            );
            let owned = display_catalog(cx);
            let state = binding.read(cx);
            let descriptor = state.agent.descriptor();
            let mode = descriptor.mode(state.mode()).map_or("", |mode| mode.label);
            let project = extensions::canonical(state.project());
            let selection = state.extension_overrides.clone();
            let contributed = crate::plugins::composer_rows(&root(), state);
            let own = owned
                .mcp
                .iter()
                .filter(|entry| entry.agent == Some(descriptor.id))
                .collect::<Vec<_>>();
            let panel_state = panel.read(cx);
            let search = panel_state.search.clone();
            let query = panel_state.search.read(cx).value().trim().to_lowercase();
            let hit = |name: &str, detail: &str| {
                query.is_empty()
                    || name.to_lowercase().contains(&query)
                    || detail.to_lowercase().contains(&query)
            };
            let heading = |name: String| {
                div()
                    .px(px(8.))
                    .pt(px(8.))
                    .pb(px(3.))
                    .text_size(px(11.5))
                    .text_color(color(theme::FAINT))
                    .child(name)
            };
            let mut rows = Vec::<AnyElement>::new();
            let mut unavailable = Vec::<(IconName, String, Block)>::new();
            let manual = library.plugins.iter().filter(|plugin| {
                plugin.on && plugin.scope == PluginScope::Manual && hit(&plugin.name, "")
            });
            if manual.clone().next().is_some() {
                rows.push(heading("手动开启的插件".into()).into_any_element());
                rows.extend(manual.map(|plugin| {
                    session_row(
                        &binding,
                        SessionToggle::Plugin(plugin.id.clone(), plugin.dir.clone()),
                        plugin.name.clone(),
                        "只在本次对话启用，不改变其他对话".into(),
                        selection.plugin_on.get(&plugin.id) == Some(&plugin.dir),
                    )
                }));
            }
            let mut services = Vec::new();
            for name in sharing_ui::requirements(&owned, &library, descriptor.id, Some((&project, &selection.plugin_on))) {
                if !own.iter().any(|o| extensions::same_server(&o.name, &name))
                    && !library.mcp.iter().any(|m| extensions::same_server(&m.name, &name))
                    && let Some(entry) = owned.mcp.iter().find(|o| extensions::same_server(&o.name, &name))
                    && hit(&sharing_ui::title(&entry.name), "缺少 MCP 服务")
                {
                    unavailable.push((IconName::Server, sharing_ui::title(&entry.name), Block {
                        why: "已有技能，还缺少对应的 MCP 服务", tab: SettingsTab::Mcp, id: entry.name.clone(), label: "去纳管",
                    }));
                }
            }
            for item in &library.mcp {
                if own
                    .iter()
                    .any(|entry| extensions::same_server(&entry.name, &item.name))
                {
                    continue;
                }
                if item.options.agents.as_ref().is_some_and(|a| !a.contains(descriptor.id)) {
                    if item.options.imported_from.is_some() && hit(&item.name, "尚未分配") {
                        unavailable.push((IconName::Server, item.name.clone(), Block {
                            why: "尚未共享给当前 Agent", tab: SettingsTab::Mcp, id: item.name.clone(), label: "去设置",
                        }));
                    }
                    continue;
                }
                let problem = blocked(
                    &library,
                    &item.scope,
                    item.owner.as_deref(),
                    item.on,
                    &project,
                    &selection.plugin_on,
                    SettingsTab::Mcp,
                    &item.name,
                );
                if let Some(problem) = problem {
                    if problem.why != "请在本对话先开启来源插件" && hit(&item.name, problem.why)
                    {
                        unavailable.push((IconName::Server, item.name.clone(), problem));
                    }
                } else if hit(&item.name, "MCP 服务") {
                    let detail = if state.mode() == agent_core::PermissionMode::ReadOnly {
                        "当前权限只开放读取类工具".into()
                    } else if let Some(plugin) = library
                        .plugins
                        .iter()
                        .find(|plugin| Some(&plugin.id) == item.owner.as_ref())
                    {
                        format!("插件「{}」", plugin.name)
                    } else {
                        "Dolina 管理".into()
                    };
                    services.push(session_row(
                        &binding,
                        if item.options.manual { SessionToggle::ManualMcp(item.name.clone(),item.transport.clone()) } else { SessionToggle::Mcp(item.name.clone()) },
                        item.name.clone(),
                        detail,
                        !selection.mcp_off.contains(&item.name) && (!item.options.manual || selection.manual_mcp_on.get(&item.name) == Some(&item.transport)),
                    ));
                }
            }
            let own_hits = own
                .iter()
                .filter(|item| hit(&item.name, &item.path.to_string_lossy()))
                .collect::<Vec<_>>();
            let toggles_own = matches!(descriptor.id, "codex" | "claude" | "pi" | "opencode" | "gemini");
            let plugin_tools = if state.link.is_some() { Vec::new() } else {
                crate::task_sources::agent_sources(&root(), &project).into_iter()
                    .filter(|(name, target)| hit(&target.name, name))
                    .map(|(name, target)| session_row(
                        &binding,
                        SessionToggle::Mcp(name.clone()),
                        target.name.clone(),
                        format!("插件「{}」· 可查看：读单条、按编号查、我的待办", target.name),
                        !selection.mcp_off.contains(&name),
                    ))
                    .collect::<Vec<_>>()
            };
            if !plugin_tools.is_empty() {
                rows.push(heading("插件提供的工具".into()).into_any_element());
                rows.extend(plugin_tools);
            }
            if !services.is_empty() || !own_hits.is_empty() {
                rows.push(heading("MCP 服务".into()).into_any_element());
                rows.extend(services);
                if !own_hits.is_empty() {
                    let expanded = panel_state.own_open || !query.is_empty();
                    let panel_click = panel.clone();
                    let panel_key = panel.clone();
                    let click_popover = popover.clone();
                    let key_popover = popover.clone();
                    let own_on = own.iter().filter(|item| !selection.mcp_off.contains(&item.name)).count();
                    let (own_title, own_detail) = if toggles_own {
                        (format!("{} 自带配置 · {own_on}/{} 个开启", descriptor.label, own.len()),
                            format!("来自 {} 自己的配置，可只对本次对话关闭", descriptor.label))
                    } else {
                        (format!("{} 自己加载 {} 个", descriptor.label, own.len()),
                            format!("在这里只能查看，改动请去 {} 自己的配置", descriptor.label))
                    };
                    let folded = compact_row(
                        if toggles_own { IconName::Server } else { IconName::Lock },
                        own_title.clone(),
                        own_detail,
                        Icon::new(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(13.))
                        .into_any_element(),
                    )
                    .id("native-extension-fold")
                    .test_support()
                    .role(Role::Button)
                    .aria_label(own_title)
                    .aria_expanded(expanded)
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded(px(8.))
                    .hover(|row| row.bg(color(theme::HOVER)))
                    .focus_visible(|row| row.bg(color(theme::HOVER)))
                    .on_click(move |_, _, cx| {
                        panel_click.update(cx, |panel, _| panel.own_open = !panel.own_open);
                        click_popover.update(cx, |_, cx| cx.notify());
                    })
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            panel_key.update(cx, |panel, _| panel.own_open = !panel.own_open);
                            key_popover.update(cx, |_, cx| cx.notify());
                        }
                    });
                    rows.push(folded.into_any_element());
                    if expanded {
                        rows.extend(own_hits.iter().map(|item| {
                            if toggles_own && extensions::valid_id(&item.name) {
                                div().ml(px(16.)).child(session_row(
                                    &binding,
                                    SessionToggle::Mcp(item.name.clone()),
                                    item.name.clone(),
                                    format!("{} 自带 · 关闭只影响本次对话", descriptor.label),
                                    !selection.mcp_off.contains(&item.name),
                                )).into_any_element()
                            } else {
                                compact_row(
                                    IconName::Lock,
                                    item.name.clone(),
                                    item.path.display().to_string(),
                                    div().into_any_element(),
                                )
                                .ml(px(16.))
                                .into_any_element()
                            }
                        }));
                    }
                }
            }
            let skill_usable = |item: &&extensions::Skill| {
                item.on
                    && item.scope.includes(&project)
                    && item.for_agent(descriptor.id)
                    && library.owner_active(item.owner.as_deref(), &project, &selection.plugin_on)
                    && !owned.skills.iter().any(|entry| entry.name == item.name && entry.native(descriptor.id))
            };
            let skills = library
                .skills
                .iter()
                .filter(skill_usable)
                .collect::<Vec<_>>();
            let visible_skills = skills
                .iter()
                .filter(|item| hit(&item.name, "技能"))
                .collect::<Vec<_>>();
            if (!skills.is_empty() && !visible_skills.is_empty()) || query.is_empty() {
                let slash = visible_skills.iter().filter(|item| item.slash_only).count();
                rows.push(heading("技能".into()).into_any_element());
                rows.push(
                    compact_row(
                        IconName::WandSparkles,
                        format!(
                            "{} 个自动选用 · {slash} 个用 / 调用",
                            visible_skills.len() - slash
                        ),
                        visible_skills
                            .iter()
                            .map(|item| item.name.as_str())
                            .collect::<Vec<_>>()
                            .join("、"),
                        div().into_any_element(),
                    )
                    .into_any_element(),
                );
            }
            let knowledge_on = crate::plugins::has_service(&root(), "knowledge");
            let builtins = crate::plugins::plugins(&root());
            let provider = |service| {
                builtins
                    .iter()
                    .map(|(manifest, _)| *manifest)
                    .find(|manifest| manifest.provides.contains(&service))
            };
            let mut bases = Vec::new();
            if knowledge_on {
                for base in &library.knowledge {
                    if let Some(problem) = blocked(
                        &library,
                        &base.scope,
                        base.owner.as_deref(),
                        base.on,
                        &project,
                        &selection.plugin_on,
                        SettingsTab::Knowledge,
                        &base.id,
                    ) {
                        if problem.why != "请在本对话先开启来源插件" && hit(&base.name, problem.why)
                        {
                            unavailable.push((IconName::FileText, base.name.clone(), problem));
                        }
                    } else if hit(&base.name, "知识库") {
                        let detail = knowledge::summary(&root(), &base.id).ok().flatten().map_or(
                            "尚未建索引".into(),
                            |summary| {
                                format!(
                                    "{} 个文件 · {}",
                                    summary.files,
                                    if summary.semantic && library.embedding.enabled() {
                                        "全文 + 语义"
                                    } else {
                                        "全文"
                                    }
                                )
                            },
                        );
                        bases.push(session_row(
                            &binding,
                            SessionToggle::Base(base.id.clone()),
                            base.name.clone(),
                            detail,
                            !selection.knowledge_off.contains(&base.id),
                        ));
                    }
                }
                if !bases.is_empty() {
                    rows.push(heading("知识库".into()).into_any_element());
                    rows.extend(bases);
                }
            } else if let Some(plugin) =
                provider("knowledge").filter(|plugin| hit(plugin.name, "内置插件已关闭"))
            {
                unavailable.push((
                    plugin.card.icon,
                    plugin.name.into(),
                    Block {
                        why: "内置插件已关闭",
                        tab: SettingsTab::Plugins,
                        id: plugin.id.into(),
                        label: "去开启",
                    },
                ));
            }
            if library.memory && hit("记忆", "带入已确认条目") {
                rows.push(heading("记忆".into()).into_any_element());
                rows.push(session_row(
                    &binding,
                    SessionToggle::Memory,
                    "记忆".into(),
                    "带入已确认条目，其余按需查".into(),
                    !selection.memory_off,
                ));
            } else if !library.memory
                && let Some(plugin) =
                    provider("memory").filter(|plugin| hit(plugin.name, "内置插件已关闭"))
            {
                unavailable.push((
                    plugin.card.icon,
                    plugin.name.into(),
                    Block {
                        why: "内置插件已关闭",
                        tab: SettingsTab::Plugins,
                        id: plugin.id.into(),
                        label: "去开启",
                    },
                ));
            }
            let mut unavailable_composer = std::collections::BTreeSet::new();
            for (index, (manifest, status)) in builtins.iter().enumerate() {
                if !manifest
                    .card
                    .points
                    .iter()
                    .any(|(key, ..)| *key == "composerActions")
                {
                    continue;
                }
                let warning =
                    super::super::plugin_cards::warning(index, &manifest.card, window, cx);
                if let Some((why, label)) = warning
                    .map(|warning| (warning.label, warning.action))
                    .or_else(|| {
                        (*status != crate::plugins::State::Active)
                            .then_some(("内置插件未开启或不可用", "去设置"))
                    })
                {
                    unavailable_composer.insert(manifest.id);
                    if hit(manifest.name, why) {
                        unavailable.push((
                            manifest.card.icon,
                            manifest.name.into(),
                            Block {
                                why,
                                tab: SettingsTab::Plugins,
                                id: manifest.id.into(),
                                label,
                            },
                        ));
                    }
                }
            }
            for (_, item) in contributed.into_iter().filter(|(id, item)| {
                !unavailable_composer.contains(id) && hit(item.group, &item.title)
            }) {
                let binding = binding.clone();
                let keyboard = binding.clone();
                let run = item.button.run;
                rows.push(heading(item.group.into()).into_any_element());
                rows.push(
                    compact_row(
                        item.icon,
                        item.title.into(),
                        item.detail,
                        action(item.button.id, None, item.button.label, false)
                            .on_click(move |_, window, cx| run(binding.clone(), window, cx))
                            .on_key_down(move |event: &gpui_kit::KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    run(keyboard.clone(), window, cx);
                                }
                            })
                            .into_any_element(),
                    )
                    .into_any_element(),
                );
            }
            if !unavailable.is_empty() {
                rows.push(heading(format!("暂不可用 {}", unavailable.len())).into_any_element());
                for (index, (icon, title, problem)) in unavailable.into_iter().enumerate() {
                    let popover = cx.entity();
                    let keyboard = problem.clone();
                    let keyboard_popover = popover.clone();
                    let go = |problem: &Block,
                              popover: &Entity<_>,
                              window: &mut Window,
                              cx: &mut App| {
                        popover.update(
                            cx,
                            |state: &mut gpui_kit::component::popover::PopoverState, cx| {
                                state.dismiss(window, cx)
                            },
                        );
                        navigation::go(problem.tab, problem.id.clone(), window, cx);
                    };
                    rows.push(
                        compact_row(
                            icon,
                            title.clone(),
                            problem.why.into(),
                            h_flex()
                                .gap(px(2.))
                                .text_size(px(11.5))
                                .text_color(color(theme::MUTED))
                                .child(problem.label)
                                .child(Icon::new(IconName::ChevronRight).size(px(11.)))
                                .into_any_element(),
                        )
                        .id(("unavailable-extension", index))
                        .test_support()
                        .role(Role::Button)
                        .aria_label(format!("{title} · {} · {}", problem.why, problem.label))
                        .tab_index(0)
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(|row| row.bg(color(theme::HOVER)))
                        .focus_visible(|row| row.bg(color(theme::HOVER)))
                        .on_click(move |_, window, cx| go(&problem, &popover, window, cx))
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                go(&keyboard, &keyboard_popover, window, cx);
                            }
                        })
                        .into_any_element(),
                    );
                }
            }
            if rows.is_empty() {
                rows.push(
                    paragraph(format!("没有匹配「{query}」的扩展"))
                        .px(px(8.))
                        .py(px(14.))
                        .into_any_element(),
                );
            }
            let searchable = library.mcp.len()
                + own.len()
                + library.knowledge.len()
                + 3
                + library
                    .plugins
                    .iter()
                    .filter(|plugin| plugin.scope == PluginScope::Manual && plugin.on)
                    .count()
                >= 10;
            let manage = move |window: &mut Window, cx: &mut App| {
                Workspace::with_global(window, cx, |workspace, window, cx| {
                    workspace.show_settings(SettingsTab::Mcp, window, cx)
                });
            };
            v_flex()
                .id("solo-extension-panel")
                .test_support()
                .w(px(340.).min(window.viewport_size().width - px(16.)))
                .rounded(px(12.))
                .overflow_hidden()
                .border_1()
                .border_color(color(theme::MENU_BORDER))
                .bg(color(theme::MENU))
                .shadow_lg()
                .child(
                    v_flex()
                        .px(px(14.))
                        .pt(px(12.))
                        .pb(px(10.))
                        .gap(px(3.))
                        .border_b_1()
                        .border_color(color(theme::MENU_BORDER))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child("这次对话可用的扩展"),
                        )
                        .child(paragraph(format!(
                            "{} · {mode} · 授权不带到群聊、自动化和交接",
                            descriptor.label
                        ))),
                )
                .when(searchable, |panel| {
                    panel.child(div().px(px(12.)).pt(px(8.)).child(
                        Input::new(&search).prefix(Icon::new(IconName::Search).size(px(13.))),
                    ))
                })
                .child(
                    v_flex()
                        .id("session-extension-rows")
                        .max_h(px(420.).min(window.viewport_size().height * 0.60))
                        .overflow_y_scroll()
                        .p(px(6.))
                        .children(rows),
                )
                .child(
                    h_flex()
                        .px(px(14.))
                        .py(px(9.))
                        .gap(px(8.))
                        .border_t_1()
                        .border_color(color(theme::MENU_BORDER))
                        .child(
                            paragraph(if selection != Default::default() {
                                "改动从下一条消息起生效"
                            } else {
                                "按项目默认开启"
                            })
                            .flex_1(),
                        )
                        .child(
                            action(
                                "manage-extensions",
                                Some(IconName::Settings),
                                "管理扩展",
                                false,
                            )
                            .h(px(22.))
                            .px(px(6.))
                            .on_click(move |_, window, cx| manage(window, cx))
                            .on_key_down(
                                move |event: &KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        cx.stop_propagation();
                                        manage(window, cx);
                                    }
                                },
                            ),
                        ),
                )
                .into_any_element()
        })
        .into_any_element()
}

fn count_label(session: &Entity<crate::session::Session>, cx: &App) -> String {
    let Ok(library) = Library::for_display(&root()) else {
        return "扩展".into();
    };
    let state = session.read(cx);
    let project = extensions::canonical(state.project());
    let selection = &state.extension_overrides;
    let permitted = |scope: &Scope, owner: Option<&str>, on| {
        on && scope.includes(&project)
            && library.owner_active(owner, &project, &selection.plugin_on)
    };
    let count = library
        .mcp
        .iter()
        .filter(|item| {
            permitted(&item.scope, item.owner.as_deref(), item.on)
                && item.options.agents.as_ref().is_none_or(|a| a.contains(state.agent.descriptor().id))
                && (!item.options.manual || selection.manual_mcp_on.get(&item.name) == Some(&item.transport))
                && !selection.mcp_off.contains(&item.name)
        })
        .count()
        + if crate::plugins::has_service(&root(), "knowledge") {
            library
                .knowledge
                .iter()
                .filter(|item| {
                    permitted(&item.scope, item.owner.as_deref(), item.on)
                        && !selection.knowledge_off.contains(&item.id)
                })
                .count()
        } else {
            0
        }
        + usize::from(library.memory && !selection.memory_off);
    let count = count
        + if state.link.is_some() { 0 } else {
            let pages = crate::plugins::worker::pages::available_in(&library, Some(&project));
            crate::task_sources::connected_targets(pages, &project)
                .into_iter()
                .filter(|(name, _, _)| !selection.mcp_off.contains(name))
                .count()
        };
    format!("扩展 {count}")
}
