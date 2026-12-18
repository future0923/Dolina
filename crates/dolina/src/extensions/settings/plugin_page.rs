use std::collections::HashMap;

use gpui_kit::{Focusable as _, Subscription};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::InputEvent;

use super::super::{Market, Plugin, PluginScope, PluginSource, plugin_cards};
use super::*;
use crate::model_settings::{self as cards, State as Pill};

const PAGE_SIZE: usize = 80;

struct Page {
    tab: usize,
    focus: [FocusHandle; 3],
    developer_focus: FocusHandle,
    selected: Option<String>,
    catalogs: HashMap<String, Option<Result<Arc<catalog::MarketCatalog>>>>,
    search: Entity<InputState>,
    limit: usize,
    _search_observer: Subscription,
}

fn load_market(
    page: &Entity<Page>,
    market: Market,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let url = market.url.clone();
    page.update(cx, |page, _| {
        page.catalogs.insert(url.clone(), None);
    });
    let page = page.clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let result = cx
            .background_spawn(async move { catalog::market_catalog(&market).map(Arc::new) })
            .await;
        let _ = workspace.update_in(cx, |_, _, cx| {
            page.update(cx, |page, _| {
                page.catalogs.insert(url, Some(result));
            });
            cx.notify();
        });
    })
    .detach();
}

fn select_tab(page: &Entity<Page>, tab: usize, window: &mut Window, cx: &mut Context<Workspace>) {
    let focus = page.update(cx, |page, _| {
        page.tab = tab;
        page.focus[tab].clone()
    });
    window.focus(&focus, cx);
    cx.notify();
}

pub(super) fn render(
    state: &Library,
    viewport: f32,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let workspace_view = cx.entity().downgrade();
    let page = window.use_keyed_state("plugin-page", cx, |window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索插件"));
        let observer = cx.subscribe(
            &search,
            move |page: &mut Page, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    page.limit = PAGE_SIZE;
                    let _ = workspace_view.update(cx, |_, cx| cx.notify());
                }
            },
        );
        Page {
            tab: 0,
            focus: std::array::from_fn(|_| cx.focus_handle()),
            developer_focus: cx.focus_handle(),
            selected: None,
            catalogs: HashMap::new(),
            search,
            limit: PAGE_SIZE,
            _search_observer: observer,
        }
    });
    if workspace.extension_jump.as_ref().is_some_and(|jump| jump.tab == SettingsTab::Plugins) {
        let index = if state.plugins.iter().any(|plugin| navigation::matches(workspace, SettingsTab::Plugins, &plugin.id)) { 0 } else { 1 };
        if page.read(cx).tab != index { page.update(cx, |page, _| page.tab = index); }
    }
    let (active, focus) = {
        let view = page.read(cx);
        (view.tab, view.focus.clone())
    };
    let focus = focus.map(|handle| handle.tab_index(0));
    let developer_focus = page.read(cx).developer_focus.clone().tab_index(0);
    let developer_keyboard = developer_focus.clone();
    let developer_pointer = developer_focus.clone();
    let developer = action("open-worker-development", Some(IconName::Terminal), "调试本地插件", false)
        .track_focus(&developer_focus)
        .on_click(cx.listener(move |_, _, window, cx| {
            if window.has_active_dialog(cx) { return; }
            window.focus(&developer_pointer, cx);
            super::worker_dev_ui::open(window, cx);
        }))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                if window.has_active_dialog(cx) { return; }
                window.focus(&developer_keyboard, cx);
                super::worker_dev_ui::open(window, cx);
            }
        }))
        .into_any_element();
    let tabs = [
        (
            "我安装的",
            Some(state.plugins.len()),
            "点插件带来的服务、技能或知识库，去对应页面设置",
        ),
        (
            "内置",
            Some(crate::plugins::plugins(&root()).len()),
            "Dolina 自带的功能，不用装；关掉后入口消失，数据保留",
        ),
        ("市场", None, "从市场里挑插件安装；装好后出现在「我安装的」"),
    ];
    let bar = h_flex()
        .mx(px(2.))
        .mt(px(26.))
        .mb(px(12.))
        .gap(px(12.))
        .child(
            h_flex()
                .id("plugin-tabs")
                .role(Role::TabList)
                .aria_label("插件")
                .flex_none()
                .p(px(3.))
                .gap(px(2.))
                .rounded(px(10.))
                .bg(color(theme::FIELD))
                .border_1()
                .border_color(color(theme::LINE_SOFT))
                .children(tabs.iter().enumerate().map(|(index, (label, count, _))| {
                    let click = page.clone();
                    let keyboard = page.clone();
                    h_flex()
                        .id(("plugin-tab", index))
                        .test_support()
                        .role(Role::Tab)
                        .aria_label(*label)
                        .aria_selected(index == active)
                        .track_focus(&focus[index].clone().tab_stop(index == active))
                        .h(px(28.))
                        .px(px(12.))
                        .gap(px(6.))
                        .rounded(px(7.))
                        .text_size(px(13.))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .text_color(color(if index == active {
                            theme::TEXT
                        } else {
                            theme::MUTED
                        }))
                        .when(index == active, |tab| {
                            tab.bg(color(theme::Tone::new(0x2a2a2d, 0xffffff)))
                        })
                        .hover(|tab| tab.text_color(color(theme::TEXT)))
                        .focus_visible(|tab| tab.border_1().border_color(color(theme::ACCENT_TEXT)))
                        .child(*label)
                        .when_some(*count, |tab, count| tab.child(meta(count.to_string())))
                        .on_click(cx.listener(move |workspace, _, window, cx| {
                            workspace.extension_jump = None;
                            select_tab(&click, index, window, cx)
                        }))
                        .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                            let next = match event.keystroke.key.as_str() {
                                "left" => (index + 2) % 3,
                                "right" => (index + 1) % 3,
                                "home" => 0,
                                "end" => 2,
                                _ => return,
                            };
                            cx.stop_propagation();
                            workspace.extension_jump = None;
                            select_tab(&keyboard, next, window, cx);
                        }))
                })),
        )
        .when(viewport > 760., |bar| {
            bar.child(
                meta(tabs[active].2)
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .text_right()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
        });
    if active == 0 && !page.read(cx).catalogs.contains_key(catalog::official::URL)
        && state.plugins.iter().any(|p| matches!(&p.source, Some(PluginSource::Market {market, ..}) if market.url == catalog::official::URL))
    {
        load_market(&page, catalog::official::market(), window, cx);
    }
    let panel = match active {
        0 if state.plugins.is_empty() => list([empty(
            "还没有安装插件。去「市场」挑一个，或者从插件包、文件夹或 Git 安装。",
        )]),
        0 => v_flex()
            .gap(px(10.))
            .children(state.plugins.iter().map(|plugin| {
                let version = market_entry(plugin, page.read(cx))
                    .and_then(|item| update_version(plugin, item))
                    .map(str::to_owned)
                    .or_else(|| plugin.worker.as_ref().and_then(|_| crate::plugins::worker::local_update_version(plugin)));
                let card = installed_card(plugin, state, version.as_deref(), viewport, workspace, window, cx);
                navigation::target(workspace, SettingsTab::Plugins, &plugin.id, card, window, cx)
            })),
        1 => plugin_cards::section(state, viewport, workspace, window, cx),
        _ => market_panel(&page, state, viewport, window, cx),
    };
    let market_page = page.clone();
    let browse = move |window: &mut Window, cx: &mut Context<Workspace>| {
        select_tab(&market_page, 2, window, cx);
        let search = market_page.read(cx).search.clone();
        window.on_next_frame(move |window, cx| search.read(cx).focus_handle(cx).focus(window, cx));
    };
    let browse_key = browse.clone();
    v_flex()
        .child(heading(
            "插件",
            "一个插件可以带来技能、MCP 服务和知识库，启用后按生效范围交给对话。",
            vec![developer, command(
                "add-plugin",
                IconName::Folder,
                "安装插件",
                false,
                FormKind::Plugin,
                cx,
            ), action("browse-plugin-market", Some(IconName::Grid2x2), "浏览市场", true)
                .on_click(cx.listener(move |workspace, _, window, cx| {
                    workspace.extension_jump = None;
                    browse(window, cx);
                }))
                .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        workspace.extension_jump = None;
                        browse_key(window, cx);
                    }
                })).into_any_element()],
        ))
        .child(bar)
        .child(
            panel
                .id("plugin-panel")
                .test_support()
                .role(Role::TabPanel)
                .aria_label(tabs[active].0),
        )
}

pub(super) fn meta(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.5))
        .text_color(color(theme::FAINT))
        .child(text.into())
}

pub(super) fn disclosure<T: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    description: &str,
    open: bool,
    cx: &mut Context<T>,
    toggle: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> AnyElement {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(format!("{}{description}", if open { "收起" } else { "展开" }))
        .aria_expanded(open)
        .tab_index(0)
        .cursor_pointer()
        .min_h(px(22.))
        .gap(px(4.))
        .px(px(2.))
        .rounded(px(5.))
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .hover(|s| s.bg(color(theme::HOVER)))
        .focus_visible(|s| s.border_color(color(theme::ACCENT_TEXT)))
        .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
            .size(px(14.)).text_color(color(theme::MUTED)))
        .child(label.into())
        // GPUI already dispatches clicks for Enter and Space on key release.
        .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
        .into_any_element()
}

fn market_entry<'a>(plugin: &Plugin, page: &'a Page) -> Option<&'a catalog::MarketItem> {
    let Some(PluginSource::Market { market, entry }) = &plugin.source else {
        return None;
    };
    let catalog = page.catalogs.get(&market.url)?.as_ref()?.as_ref().ok()?;
    catalog.items.iter().find(|item| item.name == *entry)
}

fn update_version<'a>(plugin: &Plugin, item: &'a catalog::MarketItem) -> Option<&'a str> {
    if item.incompatible.is_some() { return None; }
    if plugin.desktop.is_some() {
        let candidate = item.version.as_deref()?;
        let current = semver::Version::parse(&plugin.version).ok()?;
        return semver::Version::parse(candidate).ok()?
            .cmp_precedence(&current).is_gt().then_some(candidate);
    }
    item.version
        .as_deref()
        .filter(|version| !version.is_empty() && *version != plugin.version)
}

fn update_button(
    plugin: &Plugin,
    version: Option<&str>,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let click = plugin.clone();
    let keyboard = plugin.clone();
    action(
        format!("plugin-update-{}", plugin.id),
        Some(IconName::RefreshCw),
        version.map_or_else(
            || "检查更新".to_owned(),
            |version| format!("更新到 {version}"),
        ),
        false,
    )
    .on_click(
        cx.listener(move |_, _, window, cx| {
            open(FormKind::UpdatePlugin(click.clone()), window, cx)
        }),
    )
    .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
            cx.stop_propagation();
            open(FormKind::UpdatePlugin(keyboard.clone()), window, cx);
        }
    }))
    .into_any_element()
}

fn installed_card(
    plugin: &Plugin,
    state: &Library,
    version: Option<&str>,
    viewport: f32,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let id = plugin.id.clone();
    let desktop = plugin.desktop.is_some();
    let worker_status = plugin.worker.as_ref().map(|_| crate::plugins::worker::status(&root(), plugin));
    let source = match &plugin.source {
        Some(PluginSource::Market { market, .. }) => market.name.as_str(),
        Some(PluginSource::Direct { location }) if Path::new(location).is_absolute()
            && matches!(Path::new(location).extension().and_then(|s| s.to_str()), Some("dolina" | "tar")) => "插件包",
        Some(PluginSource::Direct { location }) if Path::new(location).is_absolute() => if worker_status.is_some() { "本地文件夹" } else { "文件夹" },
        Some(PluginSource::Direct { .. }) => "Git",
        None => "本机",
    };
    // Folder installs that start their own commands run local code outside the sandbox.
    let local_commands = matches!(&plugin.source, Some(PluginSource::Direct { location }) if Path::new(location).is_absolute())
        && state.mcp.iter().any(|entry| entry.owner.as_ref() == Some(&plugin.id) && matches!(entry.transport, crate::extensions::Transport::Stdio { .. }));
    let rollback = state
        .plugin_previous
        .contains_key(&id)
        .then(|| plugin.clone());
    let reveal = plugin.dir.clone();
    let update = plugin.source.as_ref().map(|_| plugin.clone());
    let uninstall = plugin.clone();
    let menu = Button::new(format!("plugin-more-{id}"))
        .ghost()
        .h(px(26.))
        .w(px(28.))
        .accessibility_label(format!("{} 的更多操作", plugin.name))
        .tooltip("更多操作")
        .child("···")
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = menu.label("更多操作");
            if let Some(plugin) = update.clone() {
                menu = menu.item(
                    PopupMenuItem::element(|_, _| div().child("检查更新"))
                        .accessibility_label("检查更新")
                        .on_click(move |_, window, cx| {
                            open(FormKind::UpdatePlugin(plugin.clone()), window, cx);
                        }),
                );
            }
            let reveal = reveal.clone();
            menu = menu.item(
                PopupMenuItem::element(|_, _| div().child("在访达中显示"))
                    .accessibility_label("在访达中显示")
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            );
            if let Some(plugin) = rollback.clone() {
                menu = menu.item(
                    PopupMenuItem::element(|_, _| div().child("回退"))
                        .accessibility_label("回退")
                        .on_click(move |_, window, cx| {
                            open(FormKind::RollbackPlugin(plugin.clone()), window, cx);
                        }),
                );
            }
            let uninstall = uninstall.clone();
            menu.separator().item(
                PopupMenuItem::element(|_, _| {
                    h_flex()
                        .gap(px(8.))
                        .text_color(color(theme::RED))
                        .child(Icon::new(IconName::Trash).size(px(14.)))
                        .child("卸载插件")
                })
                .accessibility_label("卸载插件")
                .on_click(move |_, window, cx| {
                    let uninstall = uninstall.clone();
                    window.defer(cx, move |window, cx| {
                        open(FormKind::UninstallPlugin(uninstall), window, cx)
                    });
                }),
            )
        });
    let tool_count = plugin.declarations.tool_categories().len();
    let page_icon = plugin.declarations.icon.as_deref().and_then(crate::assets::plugin_icon).unwrap_or(IconName::Grid2x2);
    let project = workspace.plugin_project(cx);
    let environment = project.as_deref().filter(|p| plugin.on && plugin.active(p, &Default::default())
        && plugin.declarations.environment().is_some())
        .map(|p| (p, super::service_environment::panel(plugin, p, window, cx)));
    let details_key = format!("details:{}", plugin.id);
    let show_details = environment.is_none() || workspace.plugin_pages_expanded.contains(&details_key);
    // Keep keyed input state alive while the user folds and reopens the settings.
    let panels = project.as_deref().filter(|p| plugin.active(p, &Default::default()))
        .map(|p| crate::workspace::plugin_surface::settings_panels(plugin, p, window, cx))
        .unwrap_or_default();
    let task_source = crate::plugins::worker::pages::available(&root(), project.as_deref()).into_iter()
        .find(|target| target.plugin == plugin.id && crate::task_sources::shared(&target.view));
    let connection = task_source.as_ref().and_then(|target| crate::task_sources::config(target, project.as_deref().unwrap_or(Path::new(""))));
    let controls = h_flex()
        .flex_none()
        .flex_wrap()
        .gap(px(4.))
        .when_some(version, |controls, version| {
            controls.child(update_button(plugin, Some(version), cx))
        })
        .when_some(task_source.clone(), |controls, target| {
            let keyboard = target.clone();
            controls.child(action(format!("task-source-settings-{}", plugin.id), Some(IconName::Settings),
                if connection.is_some() { "连接设置" } else { "去连接" }, false)
                .on_click(cx.listener(move |workspace, _, window, cx| workspace.open_task_connection(target.clone(), window, cx)))
                .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation(); workspace.open_task_connection(keyboard.clone(), window, cx);
                    }
                })))
        })
        .when(matches!(worker_status, Some(crate::plugins::worker::Status::Failed | crate::plugins::worker::Status::NoSandbox)), |controls| {
            let item = plugin.clone();
            let key_item = item.clone();
            let retry = |item: &Plugin, window: &mut Window, cx: &mut Context<Workspace>| {
                match crate::plugins::worker::retry(&root(), item) {
                    Ok(()) => window.push_notification("已清除出错状态，下次使用时重新启动", cx),
                    Err(error) => window.push_notification(error, cx),
                }
                cx.notify();
            };
            controls.child(action(format!("worker-retry-{}", item.id), Some(IconName::RefreshCw), "重试", false)
                .on_click(cx.listener(move |_, _, window, cx| retry(&item, window, cx)))
                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation(); retry(&key_item, window, cx);
                    }
                })))
        })
        .when(!plugin.declarations.settings.is_empty(), |controls| {
            let id = plugin.id.clone();
            let key_id = id.clone();
            controls.child(action(format!("plugin-settings-{id}"), Some(IconName::Settings), "插件设置", false)
                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        super::declarative_dialog::open(&key_id, window, cx);
                    }
                }))
                .on_click(cx.listener(move |_, _, window, cx| super::declarative_dialog::open(&id, window, cx))))
        })
        .child(switch(
            format!("plugin-{id}"),
            format!("启用插件 {}", plugin.name),
            plugin.on,
            move |state| {
                if let Some(plugin) = state.plugins.iter_mut().find(|plugin| plugin.id == id) {
                    plugin.on = !plugin.on;
                }
            },
            cx,
        ))
        .child(menu);
    let contents = state
        .mcp
        .iter()
        .filter(|entry| entry.owner.as_ref() == Some(&plugin.id))
        .map(|entry| (IconName::Server, entry.name.clone(), Some((SettingsTab::Mcp, entry.name.clone()))))
        .chain(
            state
                .skills
                .iter()
                .filter(|entry| entry.owner.as_ref() == Some(&plugin.id))
                .map(|entry| (IconName::WandSparkles, entry.name.clone(), Some((SettingsTab::Skills, entry.id.clone())))),
        )
        .chain(
            state
                .knowledge
                .iter()
                .filter(|entry| entry.owner.as_ref() == Some(&plugin.id))
                .map(|entry| (IconName::FileText, entry.name.clone(), Some((SettingsTab::Knowledge, entry.id.clone())))),
        )
        .chain(plugin.worker.iter().flat_map(|review| review.manifest.contributes.commands.iter())
            .map(|command| (IconName::WandSparkles, command.title.clone(), None)))
        .chain(plugin.worker.iter().filter(|review| review.observe).map(|_| (IconName::MessageSquare, "发送前读取消息".into(), None)))
        .chain([
            (IconName::WandSparkles, plugin.claude_commands.len(), "个斜杠命令"),
            (IconName::Bot, plugin.claude.agents.len(), "个子 Agent"),
            (IconName::Zap, plugin.claude.hooks.len(), "个钩子"),
        ].into_iter().filter(|(_, count, _)| *count > 0).map(|(icon, count, label)| (icon, format!("{count} {label}"), None)))
        .chain(plugin.declarations.agents.iter().map(|agent| (IconName::Bot, format!("Agent · {}", agent.name), None)))
        .chain(plugin.declarations.models.iter().map(|preset| (IconName::Server, format!("服务商预设 · {}", preset.name), None)));
    let sidebar = plugin.review().filter(|worker| !worker.manifest.contributes.views.is_empty());
    let expanded = workspace.plugin_pages_expanded.contains(&plugin.id);
    let composer_key = format!("composer:{}", plugin.id);
    let composer_expanded = workspace.plugin_pages_expanded.contains(&composer_key);
    let toggle = |workspace: &mut Workspace, id: &str, cx: &mut Context<Workspace>| {
        if !workspace.plugin_pages_expanded.remove(id) { workspace.plugin_pages_expanded.insert(id.to_owned()); }
        cx.notify();
    };
    v_flex()
        .id(format!("installed-card-{}", plugin.id))
        .test_support()
        .w_full()
        .gap(px(10.))
        .rounded(px(14.))
        .border_1()
        .border_color(color(theme::LINE))
        .bg(color(cards::CARD))
        .py(px(14.))
        .pl(px(16.))
        .pr(px(12.))
        .child(
            h_flex()
                .items_start()
                .gap(px(14.))
                .child(
                    h_flex()
                        .size(px(32.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(9.))
                        .bg(theme::alpha(theme::ACCENT, 0.12))
                        .text_color(color(theme::ACCENT_TEXT))
                        .child(Icon::new(plugin.declarations.icon.as_deref().and_then(crate::assets::plugin_icon)
                            .unwrap_or(if task_source.is_some() { IconName::Target } else { IconName::Grid2x2 })).size(px(16.))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .min_h(px(22.))
                                .text_size(px(14.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(if environment.is_some() {
                                    disclosure(format!("plugin-details-{}", plugin.id), plugin.name.clone(),
                                        &format!("{} 详情", plugin.name), show_details, cx,
                                        move |ws, cx| toggle(ws, &details_key, cx))
                                } else {
                                    plugin.name.clone().into_any_element()
                                })
                                .child(meta(format!("{} · {source}", plugin.version)))
                                .when(!desktop && worker_status.is_none() && local_commands, |row| row.child(badge("本地代码插件")))
                                .when(desktop || worker_status.is_some(), |row| row.child(
                                    h_flex().id(format!("plugin-sandbox-{}", plugin.id)).gap(px(4.)).px(px(6.)).py(px(2.)).rounded(px(5.))
                                        .bg(color(theme::RAISED)).text_color(color(theme::MUTED)).text_size(px(11.))
                                        .child(Icon::new(IconName::Shield).size(px(11.)).text_color(color(theme::MUTED)))
                                        .child(if desktop { "本地原生插件" } else { crate::plugins::sandbox::label() })
                                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(if desktop {
                                            "在应用进程内运行，拥有 Dolina 的权限。"
                                        } else if crate::plugins::sandbox::supported() {
                                            "只能读写自己的数据；联网和运行本机程序按安装时确认的权限"
                                        } else { "这个平台暂不支持系统沙箱，插件代码不受隔离；只安装你信任的来源" }).build(window, cx))))
                                .child(if !plugin.on {
                                    cards::status("已停用", Pill::Off)
                                } else if crate::plugins::desktop::quarantined(plugin) {
                                    cards::status("加载失败", Pill::Warn)
                                } else if let Some((_, panel)) = &environment {
                                    let (label, tone) = panel.read(cx).badge();
                                    cards::status(label, tone)
                                } else if task_source.is_some() {
                                    if let Some(config) = &connection { cards::status(format!("已连接 · {}", config.account), Pill::Ok) }
                                    else { cards::status("未连接", Pill::Warn) }
                                } else {
                                    match worker_status {
                                        Some(crate::plugins::worker::Status::Failed) => cards::status("出错 · 已停止重试", Pill::Warn),
                                        Some(crate::plugins::worker::Status::NoSandbox) => cards::status("无法启动沙箱", Pill::Warn),
                                        Some(crate::plugins::worker::Status::Idle) => cards::status("等待首次使用", Pill::Off),
                                        Some(crate::plugins::worker::Status::Running) => cards::status("运行中", Pill::Ok),
                                        None => cards::status("已启用", Pill::Ok),
                                    }
                                }),
                        )
                        .child(paragraph(if crate::plugins::desktop::quarantined(plugin) {
                            "原生扩展未通过校验或与当前客户端不兼容，请安装匹配的插件包。".into()
                        } else if worker_status == Some(crate::plugins::worker::Status::Failed) {
                            "插件进程连续 3 次异常，已停止。其他插件和对话不受影响。".into()
                        } else if worker_status == Some(crate::plugins::worker::Status::NoSandbox) {
                            "系统沙箱没有启动，插件不会在沙箱外运行。其他插件和对话不受影响。".into()
                        } else { plugin.description.clone() })),
                )
                .child(controls),
        )
        .child(
            h_flex()
                .pl(px(46.))
                .flex_wrap()
                .gap(px(10.))
                .children(contents.enumerate().map(|(index, (icon, name, target))| {
                    if let Some((tab, id)) = target {
                        return navigation::link(format!("plugin-content-{}-{index}", plugin.id), icon, name, tab, id);
                    }
                    h_flex()
                        .gap(px(5.))
                        .text_size(px(12.5))
                        .text_color(color(theme::TEXT_2))
                        .child(
                            Icon::new(icon)
                                .size(px(13.))
                                .text_color(color(theme::FAINT)),
                        )
                        .child(name).into_any_element()
                }))
                .when(tool_count > 0, |row| row.child(h_flex().gap(px(5.)).text_size(px(12.5))
                    .child(Icon::new(IconName::Wrench).size(px(12.))).child(format!("{tool_count} 个工具"))))
                .children(crate::workspace::plugin_surface::page_reviews(plugin).into_iter().map(|page| h_flex().gap(px(5.)).text_size(px(12.5))
                    .child(Icon::new(page_icon).size(px(12.))).child(format!("侧栏页面 · {}", page.title))))
                .when(task_source.is_some(), |row| row.children(plugin.review().into_iter().flat_map(|review| &review.manifest.contributes.views)
                    .filter(|view| crate::task_sources::shared(view) || view.task_source.is_some())
                    .map(|view| h_flex().gap(px(5.)).px(px(6.)).py(px(3.)).rounded(px(5.))
                        .bg(color(theme::HOVER)).text_size(px(12.))
                        .child(Icon::new(if view.surface.composer() { IconName::Rows3 } else { IconName::Target }).size(px(12.)))
                        .child(format!("{} · {}", if view.surface.composer() { "输入框" } else { "侧栏页面" }, view.title)))))
                .when_some(sidebar, |row, worker| row.children([false, true].into_iter().filter_map(|composer| {
                    let mut views = worker.manifest.contributes.views.iter().filter(|view| view.surface.composer() == composer).peekable();
                    views.peek()?;
                    let total = views.clone().count();
                    let granted = views.filter(|view| worker.approved_views.get(&view.id) == Some(view)).count();
                    let (key, open, title, icon) = if composer {
                        (&composer_key, composer_expanded, "输入框入口", IconName::Rows3)
                    } else { (&plugin.id, expanded, "页面权限", IconName::PanelLeft) };
                    let (pointer, keyboard) = (key.clone(), key.clone());
                    Some(action(format!("plugin-page-settings-{key}"), Some(icon),
                        format!("{title}　{granted} / {total}"), false)
                        .aria_expanded(open)
                        .child(Icon::new(if open { IconName::ChevronUp } else { IconName::ChevronDown }).size(px(12.)))
                        .on_click(cx.listener(move |workspace, _, _, cx| toggle(workspace, &pointer, cx)))
                        .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation(); toggle(workspace, &keyboard, cx);
                            }
                        })))
                })))
                .child(div().flex_1())
                .child(scope_menu(plugin, workspace)),
        )
        .when_some(environment.as_ref().filter(|_| show_details), |card, (_, panel)| card.child(panel.clone()))
        .when(show_details, |card| card.children(panels))
        .when_some(environment.filter(|_| show_details), |card,(project, _)| {
            let grants=state.mcp_write_rules.iter().filter(|r|r.project==project && r.category.as_ref().is_some_and(|c|c.plugin==plugin.id && c.snapshot==plugin.dir)).collect::<Vec<_>>();
            let mut rows=v_flex().rounded(px(12.)).border_1().border_color(color(theme::LINE)).overflow_hidden();
            if grants.is_empty(){rows=rows.child(meta("还没有项目授权。Agent 第一次用到设备、执行或外部类工具时会问你。").p(px(14.)));}
            for (index,rule) in grants.into_iter().enumerate(){rows=rows.child(super::rule_row(index,rule,cx));}
            card.child(v_flex().w_full().gap(px(8.)).child(h_flex().gap(px(8.)).flex_wrap().child(meta("项目授权")).child(meta("插件版本或工具变化时重新询问"))).child(rows))
        })
        .when(!plugin.claude.agents.is_empty() || !plugin.claude.hooks.is_empty(), |card| {
            card.child(super::claude_ui::controls(plugin, viewport, cx))
        })
        .when_some(sidebar, |card, worker| card.children([false, true].into_iter().filter_map(|composer| {
            if !(if composer { composer_expanded } else { expanded }) { return None; }
            let views = worker.manifest.contributes.views.iter().filter(|view| view.surface.composer() == composer);
            Some(v_flex().gap(px(10.)).pt(px(14.)).border_t_1().border_color(color(theme::LINE_SOFT))
                .child(h_flex().gap(px(8.)).items_start()
                    .child(Icon::new(IconName::Shield).size(px(14.)).text_color(color(theme::MUTED)))
                    .child(paragraph(if composer {
                        format!("{} 关掉某个入口会立即隐藏，不停用插件，草稿中已有内容保留。", super::worker_ui::COMPOSER_NOTE)
                    } else { format!("开启后与插件的生效范围一致：{}。关闭某个入口会立即收回页面及其操作，不停用插件，不删除数据。",
                        super::worker_ui::sidebar_scope(&plugin.scope)) }).flex_1().min_w_0()))
                .child(list(views.map(|view| {
                    let granted = worker.approved_views.get(&view.id) == Some(view);
                    let change = {
                        let plugin = plugin.clone();
                        let view = view.clone();
                        move |window: &mut Window, cx: &mut Context<Workspace>| {
                            if granted || composer {
                                match catalog::set_worker_page(&root(), &plugin, &view, !granted) {
                                    Ok(()) => {
                                        let notice = if !granted { "已在输入框显示这个入口" }
                                            else if composer { "输入框入口已隐藏，草稿里的内容保留" }
                                            else { "入口已从侧栏移除，插件和数据保留" };
                                        window.push_notification(notice, cx); cx.notify();
                                    }
                                    Err(error) => show_result(Err(error), window, cx),
                                }
                            } else {
                                open(FormKind::WorkerSidebar(plugin.clone(), view.clone()), window, cx);
                            }
                        }
                    };
                    let keyboard = change.clone();
                    let control = h_flex().id(format!("plugin-page-toggle-{}-{}", plugin.id, view.id)).test_support()
                        .role(Role::Switch).aria_label(format!("在{}显示{}", if composer { "输入框" } else { "侧栏" }, view.title))
                        .aria_toggled(if granted { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False })
                        .tab_index(0).cursor_pointer().rounded_full().focus_visible(|row| row.opacity(0.65))
                        .child(crate::widgets::switch(granted))
                        .on_click(cx.listener(move |_, _, window, cx| change(window, cx)))
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation(); keyboard(window, cx);
                            }
                        })).into_any_element();
                    row(Some(super::worker_ui::view_icon(view)), view.title.clone(),
                        if composer { if granted { super::worker_ui::composer_detail(view) } else { "不在输入框显示" } }
                        else if granted { "已允许显示，跟随插件生效范围" } else { "不在侧栏显示" }, vec![], vec![control])
                }))))
        })))
        .into_any_element()
}

fn scope_menu(plugin: &Plugin, workspace: &Workspace) -> AnyElement {
    let projects = workspace.project_choices();
    let options = std::iter::once(("所有项目".to_owned(), PluginScope::All))
        .chain(
            projects
                .into_iter()
                .map(|(name, root)| (name, PluginScope::Project { root })),
        )
        .chain([(PluginScope::Manual.label(), PluginScope::Manual)])
        .collect::<Vec<_>>();
    let selected = plugin.scope.clone();
    let label = options
        .iter()
        .find(|(_, scope)| *scope == selected)
        .map_or_else(|| selected.label(), |(label, _)| label.clone());
    let id = plugin.id.clone();
    Button::new(format!("plugin-scope-{id}"))
        .outline()
        .h(px(24.))
        .text_size(px(12.))
        .accessibility_label(format!("{} 的生效范围：{label}", plugin.name))
        .child(
            h_flex()
                .gap(px(6.))
                .child(Icon::new(IconName::Folder).size(px(12.)))
                .child(label)
                .child(Icon::new(IconName::ChevronDown).size(px(12.))),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = menu.label("默认在哪些项目里开启");
            for (label, scope) in options.clone() {
                let id = id.clone();
                let text = label.clone();
                let manual = scope == PluginScope::Manual;
                if manual {
                    menu = menu.separator();
                }
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        v_flex()
                            .gap(px(2.))
                            .child(text.clone())
                            .when(manual, |item| {
                                item.child(meta("默认关闭，在输入框的「扩展」里按对话打开"))
                            })
                    })
                    .accessibility_label(label)
                    .checked(selected == scope)
                    .on_click(move |_, window, cx| {
                        let result = Library::update(&root(), |state| {
                            let plugin = state
                                .plugins
                                .iter_mut()
                                .find(|plugin| plugin.id == id)
                                .ok_or("插件已不存在")?;
                            plugin.scope = scope.clone();
                            Ok(())
                        });
                        if let Err(error) = result {
                            window.push_notification(error, cx);
                        }
                        with_workspace(window, cx);
                    }),
                );
            }
            menu
        })
        .into_any_element()
}

fn market_panel(
    page: &Entity<Page>,
    state: &Library,
    viewport: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let official = catalog::official::market();
    let bundled = catalog::bundled_plugins().map(|_| Market {
        name: "本地插件".into(), url: catalog::BUNDLED_MARKET.into(),
    });
    let markets = std::iter::once(&official).chain(bundled.iter())
        .chain(state.markets.iter().filter(|m| m.url != official.url));
    let market = markets.clone()
        .find(|market| Some(&market.url) == page.read(cx).selected.as_ref())
        .or_else(|| markets.clone().next());
    if let Some(market) = market
        && !page.read(cx).catalogs.contains_key(&market.url)
    {
        load_market(page, market.clone(), window, cx);
    }
    let view = page.read(cx);
    let search = view.search.clone();
    let limit = view.limit;
    let result = market
        .and_then(|market| view.catalogs.get(&market.url))
        .cloned()
        .flatten();
    let sources: Vec<_> = markets
        .enumerate()
        .map(|(index, source)| {
            let selected = market.is_some_and(|market| market.url == source.url);
            let count = view
                .catalogs
                .get(&source.url)
                .and_then(Option::as_ref)
                .and_then(|result| result.as_ref().ok())
                .map(|catalog| catalog.items.len());
            (index, source.clone(), selected, count)
        })
        .collect();
    let source_bar = h_flex()
        .flex_wrap()
        .gap(px(4.))
        .min_w_0()
        .child(
            h_flex()
                .id("plugin-market-sources")
                .role(Role::RadioGroup)
                .aria_label("市场")
                .flex_wrap()
                .gap(px(4.))
                .children(sources.into_iter().map(|(index, source, selected, count)| {
                    let click_page = page.clone();
                    let key_page = page.clone();
                    let url = source.url;
                    let select = move |page: &Entity<Page>, cx: &mut Context<Workspace>| {
                        page.update(cx, |view, _| {
                            view.selected = Some(url.clone());
                            view.limit = PAGE_SIZE;
                        });
                        cx.notify();
                    };
                    let key_select = select.clone();
                    h_flex()
                        .id(("plugin-market-source", index))
                        .test_support()
                        .role(Role::RadioButton)
                        .aria_selected(selected)
                        .aria_label(source.name.clone())
                        .tab_index(0)
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(7.))
                        .gap(px(6.))
                        .border_1()
                        .border_color(if selected {
                            theme::alpha(theme::ACCENT, 0.35)
                        } else {
                            color(theme::MAIN).opacity(0.)
                        })
                        .text_size(px(12.5))
                        .text_color(color(if selected {
                            theme::ACCENT_TEXT
                        } else {
                            theme::MUTED
                        }))
                        .when(selected, |chip| chip.bg(theme::alpha(theme::ACCENT, 0.14)))
                        .hover(|chip| chip.text_color(color(theme::TEXT)))
                        .cursor_pointer()
                        .focus_visible(|chip| chip.border_color(color(theme::ACCENT_TEXT)))
                        .child(source.name)
                        .when_some(count, |chip, count| chip.child(meta(count.to_string())))
                        .on_click(cx.listener(move |_, _, _, cx| select(&click_page, cx)))
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                key_select(&key_page, cx);
                            }
                        }))
                })),
        )
        .child(command(
            "add-market",
            IconName::Plus,
            "添加市场",
            false,
            FormKind::NewMarket,
            cx,
        ));
    let toolbar = h_flex()
        .flex_wrap()
        .gap_x(px(12.))
        .gap_y(px(8.))
        .mb(px(10.))
        .child(source_bar)
        .child(
            div()
                .id("plugin-market-search")
                .test_support()
                .ml_auto()
                .w(if viewport <= 760. {
                    relative(1.)
                } else {
                    px(220.).into()
                })
                .child(
                    Input::new(&search)
                        .prefix(Icon::new(IconName::Search).size(px(13.)))
                        .h(px(30.)),
                ),
        );
    let body = match (market, result) {
        (None, _) => list([empty("还没有市场，先添加一个市场来源。")]),
        (_, None) => list([empty("正在读取市场目录…")]),
        (Some(market), Some(Err(error))) => {
            let market = market.clone();
            let target = page.clone();
            list([h_flex()
                .p(px(14.))
                .gap(px(12.))
                .child(
                    paragraph(format!("无法读取市场：{error}"))
                        .flex_1()
                        .min_w_0(),
                )
                .child(
                    action("market-retry", Some(IconName::RefreshCw), "重试", false).on_click(
                        cx.listener(move |_, _, window, cx| {
                            load_market(&target, market.clone(), window, cx);
                            cx.notify();
                        }),
                    ),
                )
                .into_any_element()])
        }
        (Some(market), Some(Ok(catalog))) => {
            let query = search.read(cx).value().trim().to_owned();
            let filter = query.to_lowercase();
            let mut matches = catalog.items.iter().enumerate().filter(|(_, item)| {
                [
                    item.display_name(),
                    &item.name,
                    &item.description,
                    item.author.as_ref().unwrap_or(&item.name),
                ]
                .into_iter()
                .any(|text| text.to_lowercase().contains(&filter))
            });
            let items: Vec<_> = matches
                .by_ref()
                .take(limit)
                .map(|(index, item)| market_row(&catalog, index, item, state, cx))
                .collect();
            let more = matches.next().is_some();
            let target = page.clone();
            let synced = chrono::DateTime::from_timestamp_millis(catalog.synced_at as i64)
                .map(|time| {
                    format!(
                        " · 同步于 {}",
                        time.with_timezone(&chrono::Local).format("%m-%d %H:%M")
                    )
                })
                .unwrap_or_default();
            v_flex().w_full().rounded(px(13.)).border_1().border_color(color(theme::LINE)).bg(color(cards::CARD))
                .child(v_flex().px(px(16.)).py(px(2.)).when(items.is_empty(), |body| {
                    body.child(paragraph(if query.is_empty() { "这个市场暂无插件。".to_owned() }
                        else { format!("这个市场里没有「{query}」。换个市场试试，或者从插件包、文件夹或 Git 安装。") }).py(px(20.)))
                }).children(items.into_iter().enumerate().map(|(index, item)| div()
                    .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT))).child(item))))
                .when(more, |body| body.child(div().p(px(12.)).child(action("market-more", None, "显示更多", false)
                    .on_click(cx.listener(move |_, _, _, cx| { target.update(cx, |page, _| page.limit += PAGE_SIZE); cx.notify(); })))))
                .when(market.url == catalog::official::URL, |body| {
                    let page = page.clone();
                    let label = if catalog.offline { "离线目录" } else { "Dolina 官方" };
                    body.child(h_flex().gap(px(8.)).border_t_1().border_color(color(theme::LINE_SOFT))
                        .px(px(18.)).py(px(8.)).child(meta(format!("{label}{synced} · 安装前验证签名")).flex_1())
                        .child(action("refresh-official", Some(IconName::RefreshCw), "刷新", false)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                load_market(&page, catalog::official::market(), window, cx);
                                cx.notify();
                            }))))
                })
                .when(market.url != catalog::official::URL, |body| body.child(meta(if market.url == catalog::BUNDLED_MARKET { "来自当前版本的应用包".to_owned() } else { format!("{}{synced} · 安装时锁定到提交", market.url) })
                    .border_t_1().border_color(color(theme::LINE_SOFT)).px(px(18.)).py(px(10.))
                    .whitespace_nowrap().text_ellipsis()))
        }
    };
    v_flex().child(toolbar).child(body)
}

fn market_row(
    catalog: &Arc<catalog::MarketCatalog>,
    index: usize,
    item: &catalog::MarketItem,
    state: &Library,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let installed = state.plugins.iter().find(|plugin| {
        catalog.installed_from(plugin, item)
    });
    let controls = if let Some(reason) = item.incompatible {
        meta(reason).into_any_element()
    } else { match installed {
        Some(plugin) => match update_version(plugin, item) {
            Some(version) => v_flex()
                .items_end()
                .gap(px(3.))
                .child(update_button(plugin, Some(version), cx))
                .child(meta(format!("已装 {}", plugin.version)))
                .into_any_element(),
            None => cards::status("已安装", Pill::Ok).into_any_element(),
        },
        None => command(
            ("plugin-market-install", index),
            IconName::Download,
            "安装",
            false,
            FormKind::MarketPreview(catalog.clone(), index),
            cx,
        ),
    }};
    let initials = item
        .display_name()
        .chars()
        .next()
        .map(|letter| letter.to_uppercase().collect::<String>())
        .unwrap_or_default();
    let tint = [theme::BLUE, theme::GREEN, theme::ACCENT_TEXT, theme::SLATE][item
        .name
        .bytes()
        .fold(0usize, |hash, byte| hash.wrapping_add(byte as usize))
        % 4];
    h_flex()
        .id(("plugin-market-row", index))
        .test_support()
        .min_h(px(84.))
        .py(px(12.))
        .gap(px(12.))
        .items_start()
        .child(
            h_flex()
                .size(px(34.))
                .flex_none()
                .justify_center()
                .rounded(px(10.))
                .bg(theme::alpha(tint, 0.13))
                .text_color(color(tint))
                .text_size(px(13.))
                .child(initials),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .child(item.display_name().to_owned())
                        .when_some(item.category.as_ref(), |title, category| {
                            title.child(meta(category.clone()))
                        }),
                )
                .child(paragraph(item.description.clone()))
                .when_some(item.author.as_ref(), |body, author| {
                    body.child(meta(author.clone()))
                }),
        )
        .child(div().flex_none().child(controls))
        .into_any_element()
}
