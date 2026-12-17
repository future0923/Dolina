use super::*;
use crate::extensions::approval::Delivery;
use crate::model_settings::{self as cards, State as Pill};
use crate::{
    agents::AgentKind,
    extensions::{
        Mcp, same_server,
        sharing::{self, Audience, Candidate},
    },
    host::AgentHost,
    model_settings::dialogs::{self as style, Look},
};
use std::collections::BTreeSet;

#[derive(Clone)]
pub(super) enum Route {
    Import(Vec<catalog::OwnedEntry>),
    Status(String),
    Edit(Mcp),
}
pub(super) fn agent_name(id: &str) -> String {
    AgentKind::all()
        .into_iter()
        .find(|a| a.descriptor().id == id)
        .map(|a| a.setup().name.to_string())
        .unwrap_or_else(|| id.into())
}
pub(super) fn title(name: &str) -> String {
    if name.eq_ignore_ascii_case("querycraft") {
        "QueryCraft".into()
    } else {
        name.into()
    }
}

pub(super) fn origin_chip(id: &str) -> Div {
    h_flex()
        .flex_none()
        .h(px(24.))
        .px(px(7.))
        .gap(px(5.))
        .rounded(px(7.))
        .bg(color(theme::RAISED))
        .text_color(color(theme::TEXT_2))
        .text_size(px(12.))
        .when_some(
            AgentKind::all()
                .into_iter()
                .find(|a| a.descriptor().id == id),
            |chip, a| chip.child(crate::agents::mark(a.setup(), 16.)),
        )
        .child(agent_name(id))
}

pub(super) fn control(
    id: String,
    label: &'static str,
    route: Route,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    action(id, None, label, false)
        .on_click(cx.listener(move |w, _, window, cx| open(w, route.clone(), window, cx)))
        .into_any_element()
}

pub(super) fn discovered(
    library: &Library,
    owned: &catalog::Owned,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let rows = owned
        .mcp
        .iter()
        .filter(|o| !library.mcp.iter().any(|m| same_server(&m.name, &o.name)))
        .cloned()
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return div();
    }
    let heading = section("从 Agent 发现", Some(rows.len()), "").when(rows.len() > 1, |h| {
        h.child(control(
            "mcp-import-batch".into(),
            "批量纳管",
            Route::Import(rows.clone()),
            cx,
        ))
    });
    let mut items = Vec::new();
    let needs = AgentKind::all().into_iter().map(|kind| {
        let id = kind.descriptor().id;
        (id, requirements(owned, library, id, None))
    }).collect::<Vec<_>>();
    for (i, o) in rows.iter().enumerate() {
        let agent = agent_name(o.agent.unwrap_or_default());
        let info = if let Some((target, _)) = needs.iter().find(|(target, services)| {
            services.iter().any(|name| same_server(name, &o.name))
                && !owned.mcp.iter().any(|n| n.agent == Some(*target) && same_server(&n.name, &o.name))
        }) {
            format!("{} 已有技能，还缺少对应的 MCP 服务", agent_name(target))
        } else {
            format!("{agent} 原生配置 · {}", o.path.display())
        };
        let row = row_with_source(
            Some(IconName::Server),
            title(&o.name),
            info,
            vec![],
            vec![
                control(
                    format!("mcp-found-status-{i}"),
                    "生效情况",
                    Route::Status(o.name.clone()),
                    cx,
                ),
                control(
                    format!("mcp-import-{i}"),
                    "纳入管理",
                    Route::Import(vec![o.clone()]),
                    cx,
                ),
            ],
            Some(origin_chip(o.agent.unwrap_or_default()).into_any_element()),
        );
        items.push(navigation::target(
            workspace,
            SettingsTab::Mcp,
            &o.name,
            row,
            window,
            cx,
        ));
    }
    v_flex().child(heading).child(list(items))
}

pub(super) fn requirements(
    owned: &catalog::Owned, library: &Library, agent: &str,
    scope: Option<(&Path, &crate::extensions::PluginGrants)>,
) -> BTreeSet<String> {
    let native = owned.requirements.iter()
        .filter(|(owner, _)| owner.is_none_or(|id| id == agent))
        .map(|(_, name)| name.clone());
    let shared = library.skills.iter().filter(|s| s.on && s.for_agent(agent)
        && scope.is_none_or(|(project, grants)| s.scope.includes(project)
            && library.owner_active(s.owner.as_deref(), project, grants))
        && !owned.skills.iter().any(|entry| entry.name == s.name
            && entry.agent.is_none_or(|id| id == agent)))
        .filter_map(|s| catalog::required_mcp(&s.description));
    native.chain(shared).collect()
}

pub(super) fn dependency(
    library: &Library, owned: &catalog::Owned, agent: &str, cx: &mut Context<Workspace>,
) -> Div {
    let services = requirements(owned, library, agent, None);
    if services.is_empty() { return div(); }
    let label = agent_name(agent);
    let mut rows = Vec::new();
    for name in services {
        let m = library.mcp.iter().find(|m| same_server(&m.name, &name));
        let native = owned.mcp.iter().find(|o| o.agent == Some(agent) && same_server(&o.name, &name));
        let detail = if native.is_some() {
            format!("{label} 使用自己的 MCP 配置")
        } else {
            match m {
                None => format!("{label} 已有技能，还缺少对应的 MCP 服务"),
                Some(m) if !m.on => "MCP 服务已停用".into(),
                Some(m) if m.options.agents.as_ref().is_some_and(|ids| !ids.contains(agent)) =>
                    format!("尚未共享给 {label}"),
                _ => format!("已分配给 {label}，实际可用范围取决于项目和对话设置"),
            }
        };
        let service = m.map(|m| &m.name).or_else(|| native.map(|n| &n.name)).unwrap_or(&name);
        rows.push(row(Some(IconName::WandSparkles), title(service), detail,
            vec!["MCP 服务".into()], vec![control(format!("{name}-dependency"),
                "生效情况", Route::Status(service.clone()), cx)]));
    }
    v_flex().child(section("技能依赖", None, "")).child(list(rows))
}

enum Page {
    Import,
    Results,
    Status,
    Edit,
    Stop,
}
struct Share {
    session: Option<gpui_kit::WeakEntity<crate::session::Session>>,
    revision: u64,
    merged: bool,
    focus: FocusHandle,
    modes: [FocusHandle; 2],
    page: Page,
    projects: Vec<(String, PathBuf)>,
    cwd: PathBuf,
    candidates: Vec<Candidate>,
    selection: BTreeSet<usize>,
    all: Option<bool>,
    agents: BTreeSet<String>,
    scope: Option<usize>,
    server: Option<Mcp>,
    name: String,
    native: Vec<catalog::OwnedEntry>,
    results: Vec<(String, Result<usize>)>,
    available: Option<Result<usize>>,
    message: Option<String>,
    busy: bool,
    closed: Arc<AtomicBool>,
}
fn open(w: &Workspace, route: Route, window: &mut Window, cx: &mut Context<Workspace>) {
    let projects = w.project_choices();
    let current = w.focused_session(cx);
    let cwd = mcp_card::project(w, cx);
    let view = cx.new(|cx| {
        let mut s = Share {
            session: current.map(|s| s.downgrade()),
            revision: 0,
            merged: false,
            focus: cx.focus_handle().tab_index(0).tab_stop(false),
            modes: [cx.focus_handle(), cx.focus_handle()],
            page: Page::Import,
            projects,
            cwd,
            candidates: vec![],
            selection: BTreeSet::new(),
            all: None,
            agents: BTreeSet::new(),
            scope: None,
            server: None,
            name: String::new(),
            native: vec![],
            results: vec![],
            available: None,
            message: None,
            busy: false,
            closed: Arc::new(AtomicBool::new(false)),
        };
        match route {
            Route::Import(rows) => s.start_import(rows),
            Route::Edit(server) => s.edit(server),
            Route::Status(name) => s.status(name),
        }
        s
    });
    let focus = view.read(cx).focus.clone();
    let opened = std::time::Instant::now();
    window.open_dialog(cx, move |dialog, window, cx| {
        let close = view.downgrade();
        let (scale, travel) = style::pop(opened, window, cx);
        dialog
            .centered()
            .width(px(520.0_f32
                .min(f32::from(window.viewport_size().width) - 24.)
                * scale))
            .relative()
            .top(px(travel))
            .rounded(px(16.))
            .border_color(color(theme::MENU_BORDER))
            .bg(color(theme::DIALOG))
            .entrance(DialogEntrance::Fade)
            .p_0()
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                let _ = close.update(cx, |s, _| s.closed.store(true, Ordering::Relaxed));
                true
            })
            .child(view.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

impl Share {
    fn start_import(&mut self, rows: Vec<catalog::OwnedEntry>) {
        self.page = Page::Import;
        self.message = None;
        self.selection.clear();
        self.candidates = rows.into_iter().map(Candidate::read).collect();
        if self.candidates.len() == 1 && self.candidates[0].endpoint.is_ok() {
            self.selection.insert(0);
        }
    }
    fn edit(&mut self, m: Mcp) {
        self.page = Page::Edit;
        self.name = m.name.clone();
        self.all = Some(m.options.agents.is_none());
        self.agents = m.options.agents.clone().unwrap_or_default();
        self.scope = Some(if m.options.manual {
            self.projects.len() + 1
        } else {
            match &m.scope {
                Scope::All => 0,
                Scope::Project { root } => self
                    .projects
                    .iter()
                    .position(|p| p.1 == *root)
                    .map(|i| i + 1)
                    .unwrap_or_else(|| {
                        self.projects
                            .push((root.display().to_string(), root.clone()));
                        self.projects.len()
                    }),
            }
        });
        self.server = Some(m);
        self.message = None;
    }
    fn status(&mut self, name: String) {
        self.page = Page::Status;
        self.name = name;
        self.native = catalog::agent_owned()
            .mcp
            .into_iter()
            .filter(|o| same_server(&o.name, &self.name))
            .collect();
        let library = Library::load(&root()).unwrap_or_default();
        self.revision = library.revision;
        self.merged = library.merge_mcp;
        self.server = library
            .mcp
            .into_iter()
            .find(|m| same_server(&m.name, &self.name));
        self.available = self
            .results
            .iter()
            .find(|(n, _)| n == &self.name)
            .map(|(_, r)| r.clone());
        self.message = self.available.as_ref().map(|r| match r {
            Ok(n) => format!("已连接 · {n} 个只读工具，下一轮按范围加载"),
            Err(e) => e.clone(),
        });
    }
    fn audience(&self) -> Option<Audience> {
        let agents = if self.all? {
            None
        } else if !self.agents.is_empty() {
            Some(self.agents.clone())
        } else {
            return None;
        };
        let i = self.scope?;
        let scope = if i == 0 || i > self.projects.len() {
            Scope::All
        } else {
            Scope::Project {
                root: self.projects[i - 1].1.clone(),
            }
        };
        Some(Audience {
            agents,
            scope,
            manual: i > self.projects.len(),
        })
    }
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if matches!(self.page, Page::Edit | Page::Stop) {
            let Some(m) = &self.server else { return };
            let audience = self.audience();
            if matches!(self.page, Page::Edit) && audience.is_none() {
                return;
            }
            let value = if matches!(self.page, Page::Stop) {
                None
            } else {
                audience.as_ref()
            };
            match sharing::change(&root(), m, value) {
                Ok(()) => {
                    window.close_dialog(cx);
                    with_workspace(window, cx);
                    window.push_notification(
                        if value.is_none() {
                            "已停止共享，原配置保留"
                        } else {
                            "已更新共享设置"
                        },
                        cx,
                    );
                }
                Err(e) => {
                    self.message = Some(e);
                    cx.notify();
                }
            }
            return;
        }
        let Some(audience) = self.audience() else {
            return;
        };
        let items: Vec<_> = self
            .selection
            .iter()
            .map(|&i| self.candidates[i].clone())
            .collect();
        if items.is_empty() {
            return;
        }
        let cwd = audience.cwd(&self.cwd).to_owned();
        let closed = self.closed.clone();
        self.busy = true;
        cx.notify();
        window.focus(&self.focus, cx);
        cx.spawn_in(window, async move |this, cx| {
            let (good, mut results) = cx
                .background_spawn(async move {
                    let mut good = vec![];
                    let mut results = vec![];
                    for item in items {
                        if closed.load(Ordering::Relaxed) {
                            break;
                        }
                        let name = item.source.name.clone();
                        let result = item.probe(&cwd).map(|inspected| {
                            let n = inspected.tools.iter().filter(|t| t.read_only).count();
                            good.push(inspected);
                            n
                        });
                        results.push((name, result));
                    }
                    (good, results)
                })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.closed.load(Ordering::Relaxed) {
                    return;
                }
                s.busy = false;
                if !good.is_empty() {
                    match sharing::import(&root(), &good, &audience) {
                        Ok(servers) => {
                            for (server, inspected) in servers.into_iter().zip(good) {
                                McpChecks::publish(
                                    server,
                                    audience.cwd(&s.cwd).to_owned(),
                                    Ok(inspected.tools),
                                    window,
                                    cx,
                                );
                            }
                        }
                        Err(e) => {
                            for (_, r) in &mut results {
                                if r.is_ok() {
                                    *r = Err(e.clone())
                                }
                            }
                        }
                    }
                }
                s.results = results;
                if s.results.len() == 1 && s.results[0].1.is_ok() {
                    s.status(s.results[0].0.clone())
                } else {
                    s.page = Page::Results
                }
                window.focus(&s.focus, cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.status(self.name.clone());
        let Some(m) = self.server.clone() else {
            // Refresh the native entries without starting a discovered command.
            self.message = Some(
                if self.native.is_empty() {
                    "未发现原配置，请重新扫描。"
                } else {
                    "已重新读取来源。纳入管理后可检测工具连接。"
                }
                .into(),
            );
            cx.notify();
            return;
        };
        if m.owner.is_some()
            && Library::load(&root()).map_or(true, |l| mcp_card::plugin_off(&l, &m))
        {
            self.message = Some("请先开启来源插件。".into());
            cx.notify();
            return;
        }
        if !m.on {
            self.message = Some("服务已停用，开启后可重新检测。".into());
            cx.notify();
            return;
        }
        let cwd = match &m.scope {
            Scope::Project { root } => root.clone(),
            _ => self.cwd.clone(),
        };
        self.busy = true;
        cx.notify();
        window.focus(&self.focus, cx);
        cx.spawn_in(window, async move |this, cx| {
            let (m, cwd, tools) = cx
                .background_spawn(async move {
                    let tools = bridge::probe_saved(&root(), &m, &cwd)
                        .map_err(|_| "未能读取工具，请检查服务与授权".to_string());
                    (m, cwd, tools)
                })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.busy = false;
                let result = tools.as_ref().map_err(Clone::clone).map(|tools| {
                    tools
                        .iter()
                        .filter(|t| {
                            (t.read_only || m.ask_writes)
                                && !m.blocked.contains(&t.name)
                                && m.listed_tool(&t.name)
                        })
                        .count()
                });
                McpChecks::publish(m, cwd, tools, window, cx);
                s.message = Some(match &result {
                    Ok(n) => {
                        format!("已连接 · 按当前权限可提供 {n} 个工具，实际加载还取决于对话设置。")
                    }
                    Err(e) => e.clone(),
                });
                s.available = Some(result);
                cx.notify()
            });
        })
        .detach();
    }
    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        look: Look,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Copy + 'static,
    ) -> AnyElement {
        let enabled = enabled && (!self.busy || id == "share-close");
        style::button(id, look, enabled)
            .test_support()
            .tab_stop(enabled)
            .aria_label(label)
            .when(id == "share-probe", |b| {
                b.child(Icon::new(IconName::RefreshCw).size(px(14.)))
            })
            .child(label)
            .when(enabled, |b| {
                b.on_click(cx.listener(move |s, _, w, cx| f(s, w, cx)))
            })
            .into_any_element()
    }
    fn close(&self, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        self.button("share-close", label, Look::Plain, true, cx, |s, w, cx| {
            s.closed.store(true, Ordering::Relaxed);
            w.close_dialog(cx)
        })
    }
    fn selector(&self, cx: &mut Context<Self>) -> Div {
        let mut rail = mcp_dialog::rail();
        for (all, label, id) in [
            (true, "所有 Agent", "share-all"),
            (false, "指定 Agent", "share-some"),
        ] {
            let active = self.all == Some(all);
            let select = move |s: &mut Share, cx: &mut Context<Share>| {
                s.all = Some(all);
                s.message = None;
                cx.notify();
            };
            rail = rail.child(
                h_flex()
                    .id(id)
                    .test_support()
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .track_focus(
                        &self.modes[usize::from(!all)]
                            .clone()
                            .tab_index(0)
                            .tab_stop(self.all.unwrap_or(true) == all),
                    )
                    .role(Role::RadioButton)
                    .aria_toggled(if active {
                        gpui_kit::Toggled::True
                    } else {
                        gpui_kit::Toggled::False
                    })
                    .aria_label(label)
                    .text_size(px(12.5))
                    .child(label)
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .text_color(color(if active { theme::TEXT } else { theme::MUTED }))
                    .when(active, |b| b.bg(color(theme::RAISED_2)))
                    .hover(|b| b.text_color(color(theme::TEXT)))
                    .focus_visible(|b| b.border_color(color(theme::ACCENT_TEXT)))
                    .on_click(cx.listener(move |s, _, _, cx| select(s, cx)))
                    .on_key_down(cx.listener(move |s, e: &KeyDownEvent, w, cx| {
                        match e.keystroke.key.as_str() {
                            "left" | "right" | "up" | "down" => {
                                s.all = Some(!all);
                                s.message = None;
                                w.focus(&s.modes[usize::from(all)], cx);
                                cx.notify();
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                    })),
            );
        }
        let origin = self
            .server
            .as_ref()
            .and_then(|m| m.options.imported_from.as_deref())
            .or_else(|| self.candidates.first()?.source.agent)
            .unwrap_or("");
        let mut chips = h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .gap(px(6.))
            .items_start();
        let mut count = 0;
        let origins = self
            .candidates
            .iter()
            .filter_map(|c| c.source.agent)
            .collect::<BTreeSet<_>>();
        let multi = origins.len() > 1 && matches!(self.page, Page::Import);
        for a in AgentKind::all() {
            let id = a.descriptor().id;
            if (!multi && id == origin)
                || (!cx.global::<AgentHost>().usable(a) && !self.agents.contains(id))
            {
                continue;
            }
            count += 1;
            let toggle = move |s: &mut Share, cx: &mut Context<Share>| {
                if !s.agents.remove(id) {
                    s.agents.insert(id.to_owned());
                }
                s.message = None;
                cx.notify();
            };
            chips = chips.child(
                style::agent_check(
                    format!("share-agent-{id}"),
                    a,
                    self.agents.contains(id),
                    true,
                    None,
                )
                .pl(px(6.))
                .pr(px(7.))
                .gap(px(5.))
                .flex_none()
                .test_support()
                // GPUI also dispatches this click on Enter or Space release.
                .on_click(cx.listener(move |s, _, _, cx| toggle(s, cx))),
            );
        }
        let hint = match self.all {
            Some(true) => "当前和以后接入的 Agent 都能使用。",
            Some(false) => "仅共享给勾选的 Agent，新增 Agent 不会自动加入。",
            None => "",
        };
        let origin = if multi {
            "来源 Agent".into()
        } else {
            agent_name(origin)
        };
        // Keep both the list slot and hint height independent of mode and wrapping.
        let slot = v_flex()
            .h(px(34.))
            .flex_none()
            .id("share-agent-list")
            .overflow_y_scroll()
            .when(self.all == Some(false), |d| {
                d.child(chips)
                    .when(count == 0, |d| d.child(paragraph("暂无其他可用 Agent")))
            });
        let labels = self.scope_labels();
        let current = self.scope;
        let view = cx.entity().downgrade();
        let scope = Button::new("share-scope")
            .outline()
            .w_full()
            .h(px(36.))
            .rounded(px(10.))
            .px(px(12.))
            .bg(color(theme::DIALOG_FIELD))
            .text_size(px(13.5))
            .dropdown_caret(true)
            .label(
                current
                    .map(|i| labels[i].clone())
                    .unwrap_or_else(|| "选择项目或启用方式".into()),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for i in (1..labels.len() - 1).chain([0, labels.len() - 1]) {
                    let label = &labels[i];
                    let v = view.clone();
                    menu = menu.item(
                        PopupMenuItem::element({
                            let label = label.clone();
                            move |_, _| div().child(label.clone())
                        })
                        .accessibility_label(label.clone())
                        .checked(current == Some(i))
                        .on_click(move |_, _, cx| {
                            let _ = v.update(cx, |s, cx| {
                                s.scope = Some(i);
                                s.message = None;
                                cx.notify();
                            });
                        }),
                    );
                }
                menu
            });
        v_flex()
            .gap(px(6.))
            .child(paragraph("共享给哪些 Agent"))
            .child(rail)
            .child(
                v_flex()
                    .h(px(80.))
                    .flex_none()
                    .gap(px(5.))
                    .when(self.all == Some(false), |b| b.child(slot))
                    .child(paragraph(format!(
                        "{hint}{origin} 继续使用原配置，不重复加载。"
                    ))),
            )
            .child(paragraph("生效范围"))
            .child(div().id("share-scope-field").test_support().child(scope))
    }
    fn scope_labels(&self) -> Vec<String> {
        let mut labels = vec!["所有项目".to_owned()];
        labels.extend(self.projects.iter().map(|p| p.0.clone()));
        labels.push("只在手动开启时".into());
        labels
    }
    fn status_rows(&self, cx: &App) -> Div {
        let mut rows = Vec::new();
        let current = self.session.as_ref().and_then(|s| s.upgrade());
        for a in AgentKind::all() {
            let id = a.descriptor().id;
            let session = current
                .as_ref()
                .map(|s| s.read(cx))
                .filter(|s| s.agent == a);
            let native = self.native.iter().find(|e| e.agent == Some(id));
            let assigned = self.server.as_ref().is_some_and(|m| {
                m.options
                    .agents
                    .as_ref()
                    .is_some_and(|ids| ids.contains(id))
            });
            if cx.global::<AgentHost>().get(a).binary.is_none()
                && native.is_none()
                && !assigned
                && session.is_none()
            {
                continue;
            }
            let (tag, why) = if let Some(entry) = native {
                ("原生配置", entry.path.display().to_string())
            } else {
                match &self.server {
                    None => ("未分配", "尚未纳入 Dolina 管理".into()),
                    Some(m) if !m.on => ("已停用", "请先打开服务开关".into()),
                    Some(m) if m.options.agents.is_some() && !assigned => {
                        ("未分配", "未选择该 Agent".into())
                    }
                    Some(_) if !cx.global::<AgentHost>().usable(a) => {
                        ("不可用", "请检查 Agent 安装和登录状态".into())
                    }
                    Some(m) if !m.scope.includes(&self.cwd) => ("其他项目", m.scope.label()),
                    Some(m)
                        if session
                            .is_some_and(|s| s.extension_overrides.mcp_off.contains(&m.name)) =>
                    {
                        ("已停用", "当前对话已单独关闭此服务".into())
                    }
                    Some(m)
                        if m.options.manual
                            && !session.is_some_and(|s| {
                                s.extension_overrides.manual_mcp_on.get(&m.name)
                                    == Some(&m.transport)
                                    || s.extension_overrides.group_mcp_on.get(&m.name)
                                        == Some(&m.transport)
                            }) =>
                    {
                        ("需手动开启", "在对话的扩展中开启".into())
                    }
                    Some(m) if m.owner.is_some() => {
                        ("随插件启用", "由来源插件和对话设置决定".into())
                    }
                    Some(m) if m.allowed.as_ref().is_some_and(Vec::is_empty) => {
                        ("无可用工具", "所有工具已关闭".into())
                    }
                    Some(m) => match session
                        .and_then(|s| s.mcp_delivery(&m.name, self.revision, &self.cwd))
                    {
                        Some(Delivery::Called) => ("已加载", "当前对话已成功调用此服务".into()),
                        Some(Delivery::Listed(0)) => {
                            ("无可用工具", "当前对话收到的工具列表为空".into())
                        }
                        Some(Delivery::Listed(n)) => {
                            ("已加载", format!("当前对话 · 已交付 {n} 个工具"))
                        }
                        Some(Delivery::Failed) => ("加载失败", "当前对话未能获取工具列表".into()),
                        None => match &self.available {
                            Some(Ok(0)) => ("无可用工具", "请检查工具开关和服务权限".into()),
                            Some(Err(_)) => ("连接失败", "请检查服务与授权".into()),
                            _ if session.is_some() && self.merged => {
                                ("按需加载", "当前对话通过合并入口查找工具".into())
                            }
                            _ if session.is_some() => {
                                ("待生效", "当前对话还没有加载记录，下一轮按范围加载".into())
                            }
                            Some(Ok(n)) => (
                                "已分配",
                                format!("已连接 · {n} 个工具，尚未验证该 Agent 的会话"),
                            ),
                            None => ("已分配", format!("Dolina · {}", m.scope.label())),
                        },
                    },
                }
            };
            rows.push(
                h_flex()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(9.))
                    .child(crate::agents::mark(a.setup(), 16.))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(a.setup().name)
                            .child(paragraph(why)),
                    )
                    .child(cards::status(
                        tag,
                        match tag {
                            "已加载" | "原生配置" => Pill::Ok,
                            "加载失败" | "连接失败" => Pill::Bad,
                            "待生效" | "需手动开启" | "按需加载" => Pill::Warn,
                            _ => Pill::Off,
                        },
                    ))
                    .into_any_element(),
            );
        }
        list(rows)
    }
}

impl Render for Share {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex().gap(px(12.)).pb(px(14.));
        let mut foot = h_flex()
            .items_center()
            .gap(px(8.))
            .px(px(18.))
            .py(px(15.))
            .border_t_1()
            .border_color(color(theme::LINE_SOFT));
        let heading = match self.page {
            Page::Import | Page::Edit => {
                let add = matches!(self.page, Page::Import);
                if add {
                    let batch = self.candidates.len() > 1;
                    let mut rows = Vec::new();
                    for (i, c) in self.candidates.iter().enumerate() {
                        let name = title(&c.source.name);
                        let agent = c.source.agent.unwrap_or_default();
                        let desc = match &c.endpoint {
                            Ok(Transport::Http { url }) => format!(
                                "HTTP · {}",
                                reqwest::Url::parse(url)
                                    .ok()
                                    .and_then(|v| v.host_str().map(str::to_owned))
                                    .unwrap_or_default()
                            ),
                            Ok(t) => t.label(),
                            Err(e) => e.clone(),
                        };
                        let selected = self.selection.contains(&i);
                        let selectable = batch && c.endpoint.is_ok();
                        let toggle = move |s: &mut Self, cx: &mut Context<Self>| {
                            if !s.selection.remove(&i) {
                                s.selection.insert(i);
                            }
                            cx.notify();
                        };
                        rows.push(
                            h_flex()
                                .id(("share-source", i))
                                .test_support()
                                .px(px(12.))
                                .py(px(9.))
                                .gap(px(10.))
                                .when(selectable, |r| {
                                    r.tab_index(0)
                                        .role(Role::CheckBox)
                                        .aria_label(name.clone())
                                        .aria_toggled(if selected {
                                            gpui_kit::Toggled::True
                                        } else {
                                            gpui_kit::Toggled::False
                                        })
                                        .cursor_pointer()
                                        .child(style::check_box(selected))
                                        .hover(|b| b.bg(color(theme::RAISED)))
                                        .focus_visible(|b| b.bg(color(theme::RAISED_2)))
                                        .on_click(cx.listener(move |s, _, _, cx| toggle(s, cx)))
                                })
                                .when(!selectable, |r| {
                                    r.child(
                                        Icon::new(IconName::Server)
                                            .size(px(16.))
                                            .text_color(color(theme::ORANGE)),
                                    )
                                })
                                .child(
                                    v_flex().min_w_0().flex_1().child(name).child(
                                        paragraph(format!("{desc} · {}", c.source.path.display()))
                                            .when(c.endpoint.is_err(), |p| {
                                                p.text_color(color(theme::ORANGE))
                                            }),
                                    ),
                                )
                                .child(origin_chip(agent))
                                .into_any_element(),
                        );
                    }
                    body = body.child(list(rows));
                } else if let Some(server) = &self.server {
                    let origin = server.options.imported_from.as_deref().unwrap_or_default();
                    body = body.child(list([h_flex()
                        .min_h(px(56.))
                        .p(px(12.))
                        .gap(px(10.))
                        .child(origin_chip(origin))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child("保留原配置")
                                .child(paragraph("这里的调整只影响通过 Dolina 共享的副本。")),
                        )
                        .into_any_element()]));
                    foot = foot.child(self.button(
                        "share-stop",
                        "停止共享",
                        Look::Plain,
                        true,
                        cx,
                        |s, w, cx| {
                            s.page = Page::Stop;
                            s.message = None;
                            w.focus(&s.focus, cx);
                            cx.notify()
                        },
                    ));
                }
                let audience = self.audience();
                let own_only = add
                    && audience.as_ref().is_some_and(|a| {
                        self.selection
                            .iter()
                            .any(|&i| !a.accepts(self.candidates[i].source.agent))
                    });
                let valid = audience.is_some() && (!add || !self.selection.is_empty()) && !own_only;
                let conflict = self.selection.iter().enumerate().any(|(i, &a)| {
                    self.selection.iter().skip(i + 1).any(|&b| {
                        same_server(
                            &self.candidates[a].source.name,
                            &self.candidates[b].source.name,
                        )
                    })
                });
                let summary;
                let hint = if conflict {
                    "有同名配置，请只选择一个来源。"
                } else if own_only {
                    "有服务只选中了来源 Agent，请再选一个接收方或取消勾选该服务。"
                } else if add && self.selection.is_empty() {
                    "请选择要纳管的服务。"
                } else if self.all.is_none() || self.all == Some(false) && self.agents.is_empty() {
                    "请选择接收服务的 Agent。"
                } else if self.scope.is_none() {
                    "请选择共享服务的生效范围。"
                } else if add {
                    let to = if self.all == Some(true) {
                        "所有 Agent".to_owned()
                    } else {
                        self.agents
                            .iter()
                            .map(|a| agent_name(a))
                            .collect::<Vec<_>>()
                            .join("、")
                    };
                    summary = format!(
                        "将向 {to} 共享 {} 个服务 · {}",
                        self.selection.len(),
                        self.scope_labels()[self.scope.unwrap()]
                    );
                    &summary
                } else {
                    "已有对话将在下一条消息时应用更改。"
                };
                body = body.child(self.selector(cx));
                if add {
                    body = body.child(inline_note(
                        IconName::ShieldCheck,
                        "仅共享只读工具，不复制密钥。纳管本机命令时会启动该命令。",
                        false,
                    ));
                }
                body = body.child(
                    paragraph(self.message.as_deref().unwrap_or(hint).to_owned())
                        .id("share-summary")
                        .overflow_y_scroll()
                        .h(px(38.))
                        .flex_none(),
                );
                foot = foot
                    .child(div().flex_1())
                    .child(self.close("取消", cx))
                    .child(self.button(
                        "share-confirm",
                        if self.busy {
                            "正在检查…"
                        } else if add {
                            "确认纳管"
                        } else {
                            "保存"
                        },
                        Look::Primary,
                        valid && !conflict,
                        cx,
                        Self::commit,
                    ));
                if add {
                    "纳入 Dolina 管理".into()
                } else {
                    format!("共享设置 · {}", title(&self.name))
                }
            }
            Page::Stop => {
                body = body.child(inline_note(
                    IconName::TriangleAlert,
                    self.message.clone().unwrap_or_else(|| {
                        format!(
                            "停止共享后，其他 Agent 将无法通过 Dolina 使用 {}。原配置会保留。",
                            title(&self.name)
                        )
                    }),
                    true,
                ));
                foot = foot
                    .child(div().flex_1())
                    .child(self.close("取消", cx))
                    .child(self.button(
                        "share-delete",
                        "确认停止共享",
                        Look::Destroy,
                        true,
                        cx,
                        Self::commit,
                    ));
                "停止共享".into()
            }
            Page::Results => {
                let rows = self
                    .results
                    .iter()
                    .enumerate()
                    .map(|(i, (name, r))| {
                        let label = match r {
                            Ok(n) => format!("已连接 · {n} 个只读工具"),
                            Err(e) => e.clone(),
                        };
                        let buttons = if r.is_ok() {
                            vec![
                                action(("share-detail", i), None, "生效情况", false)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.status(s.results[i].0.clone());
                                        w.focus(&s.focus, cx);
                                        cx.notify()
                                    }))
                                    .into_any_element(),
                            ]
                        } else {
                            vec![]
                        };
                        row(Some(IconName::Server), title(name), label, vec![], buttons)
                    })
                    .collect::<Vec<_>>();
                body = body.child(list(rows)).child(paragraph(
                    "原配置已保留。仅向所选 Agent 共享检查成功的服务。",
                ));
                foot = foot.child(div().flex_1()).child(self.close("完成", cx));
                format!(
                    "已纳管 {} 个服务",
                    self.results.iter().filter(|r| r.1.is_ok()).count()
                )
            }
            Page::Status => {
                if let Some(m) = &self.server {
                    body = body.child(paragraph(format!(
                        "生效范围 · {}",
                        if m.options.manual {
                            "只在手动开启时".into()
                        } else {
                            m.scope.label()
                        }
                    )));
                }
                body = body.child(self.status_rows(cx)).child(paragraph(
                    self.message.clone().unwrap_or_else(|| {
                        "显示当前项目的分配情况。原生配置优先，实际加载还取决于对话权限。".into()
                    }),
                ));
                if same_server(&self.name, "querycraft")
                    && self.server.as_ref().is_some_and(|m| !m.ask_writes)
                {
                    body = body.child(inline_note(IconName::ShieldCheck,
                        "当前仅共享只读工具。通用 SQL 工具可执行写操作，如需使用，请在「权限」中开启逐次审批。", false));
                }
                if self.server.is_some() || !self.native.is_empty() {
                    foot = foot.child(self.button(
                        "share-probe",
                        if self.busy {
                            "检测中…"
                        } else {
                            "重新检测"
                        },
                        Look::Plain,
                        true,
                        cx,
                        Self::probe,
                    ));
                }
                foot = foot.child(div().flex_1()).child(self.close("关闭", cx));
                if self
                    .server
                    .as_ref()
                    .is_some_and(|s| s.options.imported_from.is_some())
                {
                    foot = foot.child(self.button(
                        "share-adjust",
                        "共享设置",
                        Look::Plain,
                        true,
                        cx,
                        |s, w, cx| {
                            s.edit(s.server.clone().unwrap());
                            w.focus(&s.focus, cx);
                            cx.notify()
                        },
                    ));
                } else if self.server.is_none() && !self.native.is_empty() {
                    foot = foot.child(self.button(
                        "share-start",
                        "纳入管理",
                        Look::Primary,
                        true,
                        cx,
                        |s, w, cx| {
                            s.start_import(s.native.clone());
                            w.focus(&s.focus, cx);
                            cx.notify()
                        },
                    ));
                }
                format!("{} · 生效情况", title(&self.name))
            }
        };
        v_flex()
            .id("share-panel")
            .test_support()
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(heading.clone())
            .text_color(color(theme::TEXT))
            .text_size(px(13.5))
            .child(
                h_flex()
                    .px(px(18.))
                    .py(px(16.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(15.))
                    .child(Icon::new(IconName::Server).size(px(16.)))
                    .child(heading),
            )
            .child(
                v_flex()
                    .id("share-body")
                    .max_h((window.viewport_size().height - px(156.)).max(px(100.)))
                    .overflow_y_scroll()
                    .px(px(18.))
                    .child(body)
                    .when(self.busy, |b| {
                        b.opacity(0.55)
                            .capture_any_mouse_down(|_, _, cx| cx.stop_propagation())
                            .capture_key_down(|event, _, cx| {
                                if event.keystroke.key != "escape" {
                                    cx.stop_propagation();
                                }
                            })
                    }),
            )
            .child(foot)
    }
}
