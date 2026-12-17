//! Inline tool list for a managed service. Never connect just to render settings.
use super::*;
use crate::extensions::Mcp;
use crate::model_settings::{self as cards, Motion, State as Pill};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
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

#[derive(Default)]
struct Details {
    open: bool,
    changed: Option<Instant>,
    height: Rc<Cell<f32>>,
    loading: bool,
    tools: Option<Catalog>,
    calls: Vec<String>,
    source: Option<Mcp>,
    project: PathBuf,
}

pub(super) fn render(
    library: &Library,
    m: &Mcp,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let name = &m.name;
    let blocked = plugin_off(library, m);
    let project = match &m.scope {
        Scope::Project { root } => root.clone(),
        Scope::All => project(workspace, cx),
    };
    let details =
        window.use_keyed_state(format!("mcp-detail-{name}"), cx, |_, _| Details::default());
    let state = details.read(cx);
    if state.source.as_ref().is_some_and(|old| {
        old.transport != m.transport
            || old.owner != m.owner
            || old.options.secret_bundle != m.options.secret_bundle
            || old.secret_name != m.secret_name
            || old.oauth_client != m.oauth_client
            || old.on != m.on
            || state.project != project
    }) {
        details.update(cx, |d, _| *d = Details::default());
    }
    let mut checks = workspace.mcp_checks.0.borrow_mut();
    if let Some(i) = checks.iter().position(|(server, cwd, _)| {
        server == m && (cwd == &project || matches!(m.transport, Transport::Http { .. }))
    }) {
        let (server, _, tools) = checks.swap_remove(i);
        details.update(cx, |d, _| {
            d.height = Rc::new(Cell::new(d.height.get()));
            d.source = Some(server);
            d.project = project.clone();
            d.tools = Some(tools);
            d.loading = false;
        });
    }
    drop(checks);
    let state = details.read(cx);
    let open = state.open;
    let motion = Motion::new(open, state.changed.filter(|_| !cx.reduce_motion()), window);
    let height = state.height.clone();
    let (tag, extra) = if blocked {
        (cards::status("插件未开启", Pill::Off), String::new())
    } else if !m.on {
        (cards::status("已停用", Pill::Off), String::new())
    } else if state.loading {
        (cards::status("检测中…", Pill::Warn), String::new())
    } else {
        match &state.tools {
            Some(Ok(tools)) => (
                cards::status("已连接", Pill::Ok),
                format!(
                    " · {} 个工具 · {} 个只读",
                    tools.len(),
                    tools.iter().filter(|t| t.read_only).count()
                ),
            ),
            Some(Err(_)) => (cards::status("连接失败", Pill::Bad), String::new()),
            None => (cards::status("待检测", Pill::Warn), String::new()),
        }
    };
    let toggle = {
        let details = details.clone();
        let m = m.clone();
        move |_: &mut Workspace,
              _: &gpui_kit::ClickEvent,
              _: &mut Window,
              cx: &mut Context<Workspace>| {
            let load = details.update(cx, |d, _| {
                d.open = !d.open;
                d.changed = Some(Instant::now());
                if !d.open || d.loading || blocked {
                    return false;
                }
                d.project = project.clone();
                d.source = Some(m.clone());
                d.loading = true;
                true
            });
            cx.notify();
            if !load {
                return;
            }
            let d = details.downgrade();
            let source = m.clone();
            let project = project.clone();
            let generation = details.read(cx).height.clone();
            cx.spawn(async move |this, cx| {
                let (tools, calls) = cx
                    .background_spawn(async move {
                        let data = root();
                        let calls = bridge::last_calls(&data, &source.name);
                        let tools = source.on.then(|| {
                            bridge::probe_saved(&data, &source, &project)
                                .map_err(|_| "无法读取工具，请检查连接或授权。".to_owned())
                        });
                        (tools, calls)
                    })
                    .await;
                let _ = this.update(cx, |_, cx| {
                    let _ = d.update(cx, |state, _| {
                        if Rc::ptr_eq(&state.height, &generation) {
                            state.loading = false;
                            state.tools = tools;
                            state.calls = calls;
                        }
                    });
                    cx.notify();
                });
            })
            .detach();
        }
    };
    let active = name.clone();
    let next = !m.on;
    let mut actions = h_flex().gap(px(7.)).flex_none();
    if m.options.imported_from.is_some() {
        actions = actions.child(sharing_ui::control(
            format!("mcp-edit-share-{name}"),
            "共享设置",
            sharing_ui::Route::Edit(m.clone()),
            cx,
        ));
    } else if m.owner.is_none() && !matches!(m.transport, Transport::Plugin { .. }) {
        actions = actions.child(command(
            format!("mcp-edit-{name}"),
            IconName::Pencil,
            "编辑",
            false,
            FormKind::McpEdit(m.clone()),
            cx,
        ));
    }
    actions = actions
        .child(if blocked {
            div()
                .opacity(0.4)
                .child(crate::widgets::switch(false))
                .into_any_element()
        } else {
            switch(
                format!("mcp-{name}"),
                format!("启用 MCP 服务 {name}"),
                m.on,
                move |l| {
                    if let Some(s) = l.mcp.iter_mut().find(|s| s.name == active) {
                        s.on = next
                    }
                },
                cx,
            )
        })
        .child(
            cards::bare_button(format!("mcp-expand-{name}"), 28.)
                .test_support()
                .role(Role::Button)
                .aria_label(format!(
                    "{} {name} 的工具",
                    if open { "收起" } else { "展开" }
                ))
                .aria_expanded(open)
                .tab_index(0)
                .focus_visible(|b| b.border_1().border_color(color(theme::ACCENT_TEXT)))
                .on_click(cx.listener(toggle.clone()))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(14.))
                        .rotate(gpui_kit::radians(motion.turn * std::f32::consts::PI)),
                ),
        );
    let mut uses = h_flex().flex_wrap().gap(px(6.)).pl(px(46.));
    if let Some(ids) = &m.options.agents {
        for a in ids {
            uses = uses.child(sharing_ui::origin_chip(a));
        }
    } else {
        uses = uses.child(badge("所有 Agent".to_owned()));
    }
    uses = uses
        .child(sharing_ui::control(
            format!("mcp-status-{name}"),
            "生效情况",
            sharing_ui::Route::Status(name.clone()),
            cx,
        ))
        .child(badge(if m.options.manual {
            "只在手动开启时".into()
        } else {
            m.scope.label()
        }));
    let title = h_flex()
        .gap(px(7.))
        .flex_wrap()
        .text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM)
        .child(sharing_ui::title(name))
        .when_some(m.options.imported_from.as_ref(), |row, id| {
            row.child(badge(format!("来自 {}", sharing_ui::agent_name(id))))
        })
        .children(navigation::source(library, m.owner.as_deref()))
        .child(tag);
    let secret = if m.secret_name.is_some() {
        " · 密钥已保存"
    } else {
        ""
    };
    let top =
        v_flex()
            .id(format!("mcp-top-{name}"))
            .test_support()
            .px(px(16.))
            .py(px(14.))
            .gap(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(toggle))
            .child(
                h_flex()
                    .gap(px(14.))
                    .child(
                        h_flex()
                            .size(px(32.))
                            .flex_none()
                            .justify_center()
                            .rounded(px(9.))
                            .bg(color(theme::RAISED))
                            .child(Icon::new(IconName::Server).size(px(16.))),
                    )
                    .child(v_flex().flex_1().min_w_0().gap(px(3.)).child(title).child(
                        paragraph(format!("{}{secret}{extra}", if super::super::sharing::safe_source(m) {
                            m.transport.label()
                        } else {
                            "请停止共享后手动添加".into()
                        })).truncate(),
                    ))
                    .child(cards::stop_mouse(actions)),
            )
            .child(cards::stop_mouse(uses));
    let body = (motion.height > 0.).then(|| {
        let state = details.read(cx);
        let tools = state.tools.clone();
        let calls = state.calls.clone();
        let loading = state.loading;
        let content = inner(library, m, tools, calls, loading, cx)
            .id(format!("mcp-fold-{name}"))
            .test_support()
            .opacity(motion.alpha);
        let measure = height.clone();
        let wrap = div().on_children_prepainted(move |children, _, _| {
            if let Some(first) = children.first() {
                measure.set(f32::from(first.size.height));
            }
        });
        if motion.height >= 1. {
            wrap.child(content).into_any_element()
        } else {
            wrap.h(px(height.get() * motion.height))
                .overflow_hidden()
                .child(content.flex_none())
                .into_any_element()
        }
    });
    v_flex()
        .mb(px(10.))
        .rounded(px(14.))
        .border_1()
        .border_color(color(theme::LINE_SOFT))
        .bg(color(cards::CARD))
        .child(top)
        .children(body)
        .into_any_element()
}
#[derive(Clone, Copy)]
enum ProcessChange {
    PerSession(bool),
    Idle(u16),
}

fn set_process(data: &Path, expected: &Mcp, change: ProcessChange) -> Result<()> {
    Library::update(data, |state| {
        let m = state
            .mcp
            .iter_mut()
            .find(|s| **s == *expected)
            .ok_or("服务配置已变化，请重新选择")?;
        if !matches!(m.transport, Transport::Stdio { .. }) {
            return Err("只有本机命令可以设置进程".into());
        }
        match change {
            ProcessChange::PerSession(value) => m.per_session = value,
            ProcessChange::Idle(value @ (0 | 5 | 10 | 30)) => m.idle_minutes = value,
            ProcessChange::Idle(_) => return Err("请选择有效的空闲时间".into()),
        }
        Ok(())
    })
}

#[test]
fn process_changes_require_current_stdio_and_keep_other_settings() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    Library::update(data, |l| {
        l.add_mcp("local", Transport::parse("sample")?)?;
        l.add_mcp("remote", Transport::parse("https://example.org/mcp")?)
    })
    .unwrap();
    let local = || Library::load(data).unwrap().mcp.remove(0);
    let initial = local();
    set_process(data, &initial, ProcessChange::PerSession(true)).unwrap();
    assert!(set_process(data, &initial, ProcessChange::Idle(30)).is_err());
    for i in [5, 10, 30, 0] {
        set_process(data, &local(), ProcessChange::Idle(i)).unwrap();
        assert_eq!(
            local(),
            Mcp {
                idle_minutes: i,
                per_session: true,
                ..initial.clone()
            }
        );
    }
    assert!(set_process(data, &local(), ProcessChange::Idle(2)).is_err());
    let remote = Library::load(data).unwrap().mcp.remove(1);
    assert!(set_process(data, &remote, ProcessChange::PerSession(true)).is_err());
}

fn process_options(m: &Mcp, cx: &mut Context<Workspace>) -> Div {
    let choices = [
        (5, "5 分钟"),
        (10, "10 分钟"),
        (30, "30 分钟"),
        (0, "一直开着"),
    ];
    let idle = m.idle_minutes;
    let label = choices
        .iter()
        .find(|(value, _)| *value == idle)
        .map_or("10 分钟", |(_, label)| *label);
    let title = if idle == 0 {
        label.to_owned()
    } else {
        format!("{label}后关闭")
    };
    let expected = m.clone();
    let workspace = cx.entity().downgrade();
    let menu = Button::new(format!("mcp-idle-{}", m.name))
        .outline()
        .h(px(26.))
        .text_size(px(12.))
        .accessibility_label(format!("空闲时间，{title}"))
        .child(
            h_flex()
                .gap(px(6.))
                .child(title)
                .child(Icon::new(IconName::ChevronDown).size(px(12.))),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = menu.label("空闲多久后关闭进程");
            for (value, label) in choices {
                let workspace = workspace.clone();
                let expected = expected.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        v_flex()
                            .child(label)
                            .when(value == 0, |item| item.child(paragraph("直到退出 Dolina")))
                    })
                    .accessibility_label(label)
                    .checked(idle == value)
                    .on_click(move |_, window, cx| {
                        let _ = workspace.update(cx, |_, cx| {
                            show_result(
                                set_process(&root(), &expected, ProcessChange::Idle(value)),
                                window,
                                cx,
                            );
                        });
                    }),
                );
            }
            menu
        });
    let modes = mcp_dialog::rail()
        .id(format!("mcp-mode-{}", m.name))
        .role(Role::RadioGroup)
        .aria_label(format!("{} 的进程", m.name))
        .children(
            [(false, "同一项目共用"), (true, "每个对话单独启动")]
                .into_iter()
                .map(|(per, label)| {
                    let expected = m.clone();
                    let selected = per == m.per_session;
                    h_flex()
                        .id(format!("mcp-mode-{}-{per}", m.name))
                        .test_support()
                        .role(Role::RadioButton)
                        .aria_label(label)
                        .aria_selected(selected)
                        .tab_index(0)
                        .h(px(26.))
                        .px(px(9.))
                        .text_size(px(12.5))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(gpui_kit::transparent_black())
                        .text_color(color(theme::TEXT_2))
                        .when(selected, |b| {
                            b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT))
                        })
                        .hover(|b| b.text_color(color(theme::TEXT)))
                        .focus_visible(|b| b.border_color(color(theme::ACCENT_TEXT)))
                        .child(label)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            if !selected {
                                show_result(
                                    set_process(&root(), &expected, ProcessChange::PerSession(per)),
                                    window,
                                    cx,
                                );
                            }
                        }))
                }),
        );
    h_flex()
        .flex_wrap()
        .gap(px(10.))
        .child(h_flex().gap(px(8.)).child(paragraph("进程")).child(modes))
        .child(h_flex().gap(px(8.)).child(paragraph("空闲")).child(menu))
}

fn inner(
    library: &Library,
    m: &Mcp,
    tools: Option<Result<Vec<bridge::ToolSummary>>>,
    calls: Vec<String>,
    loading: bool,
    cx: &mut Context<Workspace>,
) -> Div {
    let name = &m.name;
    if plugin_off(library, m) {
        return v_flex()
            .px(px(16.))
            .pb(px(14.))
            .child(paragraph("请先开启来源插件。"));
    }
    let mut fold = v_flex()
        .px(px(16.))
        .pb(px(14.))
        .gap(px(9.))
        .child(inline_note(
            IconName::ShieldCheck,
            "经 Dolina 代理交给 Agent。默认只开放标为只读的工具，其他工具需要写操作权限。",
            false,
        ))
        .when(matches!(m.transport, Transport::Stdio { .. }), |fold| {
            fold.child(process_options(m, cx))
        })
        .child(
            h_flex()
                .gap(px(8.))
                .flex_wrap()
                .child(paragraph(if m.ask_writes {
                    "写操作逐次审批"
                } else {
                    "只读工具"
                }))
                .child(div().flex_1())
                .child(command(
                    format!("mcp-write-{name}"),
                    IconName::ShieldCheck,
                    "权限",
                    false,
                    FormKind::McpWrite(m.clone()),
                    cx,
                ))
                .child(command(
                    format!("mcp-tools-{name}"),
                    IconName::RefreshCw,
                    "重新读取工具",
                    false,
                    FormKind::Probe(m.clone()),
                    cx,
                )),
        )
        .when_some(mcp_dialog::login_row(m, cx), |b, row| b.child(row));
    if loading {
        fold = fold.child(paragraph("正在读取工具列表…"));
    } else if !m.on {
        fold = fold.child(paragraph("服务已停用，开启后可读取工具。"));
    } else if let Some(result) = tools {
        match result {
            Ok(tools) if tools.is_empty() => fold = fold.child(paragraph("没有可用工具。")),
            Err(msg) => fold = fold.child(paragraph(msg).text_color(color(theme::ORANGE))),
            Ok(tools) => {
                let mut rows = Vec::new();
                for t in tools {
                    let allowed = m.listed_tool(&t.name);
                    let writable = t.read_only || m.ask_writes;
                    let selectable = allowed && writable;
                    let enabled = selectable && !m.blocked.contains(&t.name);
                    let server = m.name.clone();
                    let transport = m.transport.clone();
                    let key = t.name.clone();
                    let toggle = h_flex()
                        .id(format!("mcp-tool-{name}-{}", t.name))
                        .test_support()
                        .role(Role::Switch)
                        .aria_label(format!("开放工具 {}", t.name))
                        .aria_toggled(if enabled {
                            gpui_kit::Toggled::True
                        } else {
                            gpui_kit::Toggled::False
                        })
                        .child(crate::widgets::switch(enabled))
                        .when(!selectable, |b| b.opacity(0.4))
                        .when(selectable, |b| {
                            b.tab_index(0)
                                .cursor_pointer()
                                .rounded_full()
                                .focus_visible(|b| {
                                    b.border_1().border_color(color(theme::ACCENT_TEXT))
                                })
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    let result = Library::update(&root(), |l| {
                                        let s = l
                                            .mcp
                                            .iter_mut()
                                            .find(|s| s.name == server && s.transport == transport)
                                            .ok_or("服务配置已变化")?;
                                        if enabled {
                                            s.blocked.insert(key.clone());
                                        } else {
                                            s.blocked.remove(&key);
                                        }
                                        Ok(())
                                    });
                                    show_result(result, window, cx);
                                }))
                        });
                    let rules = library
                        .mcp_write_rules
                        .iter()
                        .filter(|r| r.server == *name && r.tool == t.name)
                        .map(|r| rule_tag(crate::store::project_name(&r.project)));
                    rows.push(
                        h_flex()
                            .gap(px(9.))
                            .px(px(12.))
                            .py(px(9.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .text_size(px(12.5))
                                    .child(div().truncate().child(t.name.clone()))
                                    .child(paragraph(t.description).truncate())
                                    .children(rules),
                            )
                            .child(if !allowed {
                                cards::status("请重新读取", Pill::Warn)
                            } else if t.read_only {
                                cards::status("只读", Pill::Ok)
                            } else if !writable {
                                cards::status("需写权限", Pill::Off)
                            } else {
                                cards::status("会改动", Pill::Warn)
                            })
                            .child(toggle)
                            .into_any_element(),
                    );
                }
                fold = fold.child(list(rows));
            }
        }
    }
    if !calls.is_empty() {
        fold = fold
            .child(paragraph("最近调用"))
            .children(calls.into_iter().map(paragraph));
    }
    fold
}
