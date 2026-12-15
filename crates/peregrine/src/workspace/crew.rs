//! The 智能体 page: reusable agents, teams, flows and the run center.
//! Layout follows `design/peregrine-prototype.html#crew-teams` (the `.ma-*` styles).

use super::*;
use crate::crew::{self as data, Glyph, How, Hue, Library, Pin, Team};
use crate::model_settings::menu::{self, Entry, Highlight, Item};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};

mod ask;
mod calls;
mod delegate;
mod draft;
mod editor;
mod flow;
mod runs;
#[cfg(all(test, feature = "ui-test"))]
mod tests;

pub(crate) use delegate::{CrewHit, crew_chip, crew_chip_element, crew_locks, crew_mark};
pub(crate) use runs::{crew_cards, crew_has_cards};
pub(crate) use calls::crew_role_mark;

pub(super) const VIOLET: theme::Tone = theme::Tone::new(0xa78bfa, 0x8154d1);
pub(super) const TEAL: theme::Tone = theme::Tone::new(0x47b7ae, 0x11867b);
/// `--ma-paper`: side mixed 55% into main.
pub(super) const PAPER: theme::Tone = theme::Tone::new(0x1a1a1b, 0xf9f9fb);
const TABS: [&str; 3] = ["我的智能体", "团队", "运行中心"];
const NOUNS: [&str; 2] = ["智能体", "团队"];
const RUN_FILTERS: [&str; 4] = ["全部", "待处理", "执行中", "已结束"];

pub(super) struct Crew {
    pub(super) opened: Option<Instant>,
    pub(super) focus: FocusHandle,
    scroll: ScrollHandle,
    pub(super) tab: usize,
    /// `None` when `crew.json` could not be read: nothing is saved over it.
    pub(super) library: Option<Library>,
    folder: Option<PathBuf>,
    search: Entity<InputState>,
    run_filter: usize,
    pub(super) flow: Option<flow::Flow>,
    pub(super) runs: runs::Runs,
    /// Agents the conversations' main agents called while they work.
    pub(super) calls: calls::Calls,
    /// 项目里的智能体: the project's name and its `.claude/agents`, read when the tab opens.
    project: Option<(String, PathBuf, Vec<data::project::Agent>)>,
    _search: Subscription,
}

impl Crew {
    pub(super) fn new(on_disk: bool, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let folder = on_disk.then(crate::host::data_dir);
        let library = match &folder {
            Some(dir) => match Library::load(dir) {
                Ok(library) => Some(library),
                Err(error) => {
                    window.push_notification(format!("无法读取智能体配置：{error}"), cx);
                    None
                }
            },
            None => Some(Library::default()),
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索智能体"));
        let subscription = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) { cx.notify(); }
        });
        Self { opened: None, focus: cx.focus_handle(), scroll: ScrollHandle::new(), tab: 0, library, folder: folder.clone(), search,
            run_filter: 0, flow: None, runs: runs::Runs::new(folder), calls: calls::Calls::new(on_disk, cx), project: None, _search: subscription }
    }
}

impl Workspace {
    pub(super) fn show_crew(&mut self, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.plugin_surface.close();
        self.settings = None;
        self.overview.hide();
        self.automation.opened = None;
        self.close_project_card(cx);
        self.project_menu_open = None;
        if self.crew.opened.is_none() { self.crew.opened = Some(Instant::now()); }
        self.crew_tab(tab, window, cx);
        window.focus(&self.crew.focus, cx);
        cx.notify();
    }

    pub(super) fn close_crew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.crew.opened.is_some() && self.crew.flow.as_ref().is_some_and(|flow| flow.changed) {
            self.crew_guard(|this, window, cx| {
                this.crew.flow = None;
                this.close_crew(window, cx);
            }, window, cx);
            return;
        }
        self.crew.flow = None;
        if self.crew.opened.take().is_some() {
            self.read_visible_sessions(cx);
            self.focus_pane(self.focused, true, window, cx);
            cx.notify();
        }
    }

    pub(super) fn crew_tab(&mut self, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.crew.tab != tab {
            self.crew.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.crew.tab = tab;
        self.crew.run_filter = 0;
        if tab == 0 { self.crew_read_project(cx); }
        if let Some(noun) = NOUNS.get(tab) {
            self.crew.search.update(cx, |search, cx| {
                search.set_value("", window, cx);
                search.set_placeholder(format!("搜索{noun}"), window, cx);
            });
        }
        cx.notify();
    }

    /// Reads the current project's `.claude/agents` for 项目里的智能体.
    fn crew_read_project(&mut self, cx: &App) {
        let path = self.focused_session(cx).map(|session| session.read(cx).project().to_path_buf())
            .filter(|path| path.is_dir())
            .or_else(|| self.project_choices().into_iter().map(|(_, path)| path).find(|path| path.is_dir()));
        self.crew.project = path.map(|path| (self.project_title(&path), path.clone(), data::project::load(&path)));
    }

    fn crew_project_role(&self, index: usize, cx: &App) -> Option<data::Role> {
        Some(claude_role(self.crew.project.as_ref()?.2.get(index)?, cx))
    }

    fn crew_project_copy(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(role) = self.crew_project_role(index, cx) else { return };
        let file = self.crew.project.as_ref().and_then(|(_, _, agents)| agents.get(index)).map(|agent| agent.file.clone()).unwrap_or_default();
        self.open_role(role, editor::Origin::Copy(file), window, cx);
    }

    fn crew_project_use(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(role) = self.crew_project_role(index, cx) else { return };
        self.crew_draft(crate::crew_run::Plan::roles(vec![role], false), false, window, cx);
    }

    fn render_project_agents(&self, columns: usize, tile: f32, gap: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (name, _, agents) = self.crew.project.as_ref()?;
        if agents.is_empty() { return None; }
        let tiles: Vec<AnyElement> = agents.iter().enumerate().map(|(index, agent)| {
            let key = SharedString::from(format!("crew-project-{index}"));
            let open = v_flex().id(SharedString::from(format!("{key}-open"))).group(key.clone()).w_full().flex_1().gap(px(13.)).rounded(px(6.))
                .tab_index(0).role(Role::Button).aria_label(format!("复制 {}", agent.name)).cursor_pointer()
                .child(h_flex().w_full().gap(px(9.))
                    .child(crate::extensions::settings::claude_ui::mark(&agent.name, &agent.desc, agent.color.as_deref(), false))
                    .child(div().min_w_0().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                        .group_hover(key.clone(), |style| style.text_color(color(theme::ACCENT_TEXT))).child(agent.name.clone()))
                    .child(tag("项目文件")))
                .child(div().text_size(px(13.)).line_height(relative(1.65)).text_color(color(theme::TEXT_2)).child(agent.desc.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.crew_project_copy(index, window, cx)));
            tile_box(tile).child(open)
                .child(tile_footer()
                    .child(div().flex_1().min_w_0().truncate().font_family("IBM Plex Mono").text_size(px(12.)).text_color(color(theme::MUTED)).child(agent.file.clone()))
                    .child(action(SharedString::from(format!("{key}-copy")), "复制", Some(Lucide::Copy), Kind::Ghost, true)
                        .on_click(cx.listener(move |this, _, window, cx| this.crew_project_copy(index, window, cx))))
                    .child(action(SharedString::from(format!("{key}-use")), "委派", None, Kind::Plain, true)
                        .on_click(cx.listener(move |this, _, window, cx| this.crew_project_use(index, window, cx)))))
                .into_any_element()
        }).collect();
        let mut rows = vec![];
        let mut tiles = tiles.into_iter().peekable();
        while tiles.peek().is_some() {
            let row: Vec<AnyElement> = tiles.by_ref().take(columns).collect();
            rows.push(div().flex().flex_row().w_full().gap(px(gap)).children(row));
        }
        Some(v_flex().id("crew-project").test_support().mt(px(30.))
            .child(v_flex().mb(px(20.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("项目里的智能体"))
                .child(small(format!("从 {name}/.claude/agents 读取，Claude Code 也会用到它们。要修改请编辑文件，或复制为我的智能体。"))))
            .child(v_flex().w_full().gap(px(gap)).children(rows))
            .into_any_element())
    }

    /// Publishes a change to `crew.json`. Returns false and keeps the old
    /// library when the file can't be written.
    pub(super) fn crew_commit(&mut self, next: Library, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(dir) = &self.crew.folder && let Err(error) = next.save(dir) {
            window.push_notification(format!("无法保存智能体配置：{error}"), cx);
            return false;
        }
        self.crew.library = Some(next);
        cx.notify();
        true
    }

    pub(super) fn render_crew(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let width = f32::from(window.viewport_size().width) - RAIL_WIDTH;
        let rail = self.render_rail(window, cx).into_any_element();
        let enter = settings::fade(self.crew.opened, window, cx);
        let tiny = width <= 690.;
        let mid = width <= 940.;
        let (top, side, bottom) = if tiny { (22., 14., 22.) } else if mid { (28., 20., 28.) } else { (46., 38., 64.) };
        let body = if self.crew.flow.is_some() {
            self.render_flow(width, window, cx)
        } else {
            let content = if self.crew.tab == 2 { self.render_runs(tiny, cx) } else { self.render_library(width.min(1120.) - 2. * side, tiny, window, cx) };
            div().id("crew-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.crew.scroll)
                .child(v_flex().w_full().max_w(px(1120.)).mx_auto().pt(px(top)).px(px(side)).pb(px(bottom)).child(content)).into_any_element()
        };
        qa_resize_root(h_flex()).key_context(CONTEXT).size_full().relative().bg(color(theme::MAIN)).text_color(color(theme::TEXT))
            .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
            .child(rail)
            .child(v_flex().id("crew-page").test_support().track_focus(&self.crew.focus).flex_1().h_full().min_w_0().opacity(enter)
                .text_size(px(13.5)).line_height(relative(1.5))
                .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if this.crew.flow.is_some() {
                        if this.flow_key(event, window, cx) { cx.stop_propagation(); }
                        return;
                    }
                    if event.keystroke.key == "escape" && !event.is_held {
                        cx.stop_propagation();
                        this.close_crew(window, cx);
                    }
                }))
                .child(self.render_crew_top(width, cx))
                .child(body))
            .children(self.render_session_toasts(window, cx)).into_any_element()
    }

    fn render_crew_top(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let tiny = width <= 690.;
        let mid = width <= 940.;
        let pending = self.crew.runs.pending();
        let tabs = h_flex().h_full().gap(px(if tiny { 12. } else { 22. })).when(tiny, |tabs| tabs.flex_1().min_w_0())
            .children(TABS.iter().enumerate().map(|(index, label)| {
                let current = self.crew.tab == index;
                h_flex().id(("crew-tab", index)).test_support().relative().h_full().px(px(2.)).gap(px(6.)).flex_none()
                    .tab_index(0).role(Role::Tab).aria_label(*label).aria_selected(current)
                    .text_size(px(if tiny { 12.5 } else { 13.5 })).whitespace_nowrap().cursor_pointer()
                    .text_color(color(if current { theme::TEXT } else { theme::MUTED }))
                    .hover(|style| style.text_color(color(theme::TEXT)))
                    .focus_visible(|style| style.bg(color(theme::HOVER)))
                    .child(*label)
                    .when(index == 2 && pending > 0, |tab| tab.child(badge(pending.to_string())))
                    .when(current, |tab| tab.child(div().absolute().bottom_0().left_0().right_0().h(px(2.)).rounded(px(4.)).bg(color(theme::ACCENT))))
                    .on_click(cx.listener(move |this, _, window, cx| this.crew_guard(move |this, window, cx| {
                        this.crew.flow = None;
                        this.crew_tab(index, window, cx);
                    }, window, cx)))
            }));
        h_flex().h(px(if tiny { 50. } else { 62. })).flex_none().border_b_1().border_color(color(theme::LINE_SOFT))
            .pl(px(if tiny { 26. } else if mid { 18. } else { 32. })).pr(px(if tiny { 12. } else if mid { 18. } else { 32. }))
            .gap(px(if tiny { 6. } else if mid { 18. } else { 30. }))
            .when(!tiny, |top| top.child(h_flex().gap(px(9.)).flex_none().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(Lucide::Bot).size(px(16.))).child("智能体")))
            .child(tabs)
            .when(!tiny, |top| top.child(div().flex_1()))
            .child(icon_button("crew-back", Lucide::X, 28.).test_support().tab_index(0).role(Role::Button).aria_label("回到对话")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("回到对话").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.close_crew(window, cx))))
    }

    fn render_library(&self, room: f32, tiny: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.crew.tab;
        let noun = NOUNS[tab];
        let about = ["创建可复用的角色，单独对话或交给当前 Agent 调用。",
            "锁定成员版本和并发上限。协作方式可选全员执行、主 Agent 选人或固定流程。"][tab];
        let head = h_flex().gap(px(9.)).mb(px(if tiny { 16. } else { 28. })).when(tiny, |head| head.flex_wrap())
            .child(v_flex().flex_1().min_w_0().when(tiny, |text| text.w_full())
                .child(div().text_size(px(22.)).line_height(px(33.)).font_weight(FontWeight::SEMIBOLD).child(TABS[tab]))
                .child(div().mt(px(6.)).text_size(px(13.5)).line_height(relative(1.65)).text_color(color(theme::MUTED)).child(about)))
            .child(action(("crew-ai", tab), "用 AI 起草", Some(Lucide::Wand), Kind::Plain, false)
                .on_click(cx.listener(move |this, _, window, cx| this.crew_ai(tab == 1, window, cx))))
            .child(action(("crew-create", tab), format!("新建{noun}"), Some(Lucide::Plus), Kind::Primary, false)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if tab == 0 { this.edit_role(None, window, cx) } else { this.edit_team(None, window, cx) }
                })));
        let Some(library) = &self.crew.library else {
            return v_flex().child(head).child(note("智能体配置无法读取。为保护已有内容，这里不会保存改动。", true, Lucide::Shield)).into_any_element();
        };
        let query = self.crew.search.read(cx).value().trim().to_lowercase();
        let total = if tab == 0 { library.roles().len() } else { library.teams().len() };
        let mut tiles = vec![];
        let gap = 16.;
        let columns = (((room + gap) / (305. + gap)).floor() as usize).max(1);
        let tile = ((room - gap * (columns as f32 - 1.)) / columns as f32).max(0.);
        if tab == 0 {
            for role in library.roles() {
                let text = format!("{} {} {}", role.name, role.desc, engine_name(&role.engine)).to_lowercase();
                if !query.is_empty() && !text.contains(&query) { continue; }
                tiles.push(self.role_tile(role, tile, cx));
            }
        } else {
            for team in library.teams() {
                let names = member_names(library, team);
                let text = format!("{} {} {}", team.name, names, team.how.label()).to_lowercase();
                if !query.is_empty() && !text.contains(&query) { continue; }
                tiles.push(self.team_tile(library, team, tile, cx));
            }
        }
        let shown = tiles.len();
        let search = h_flex().flex_wrap().gap(px(9.))
            .child(h_flex().flex_1().max_w(px(310.)).gap(px(9.)).min_w(px(160.))
                .child(Icon::new(Lucide::Search).size(px(14.)).text_color(color(theme::MUTED)))
                .child(div().id("crew-search").test_support().flex_1().min_w_0().h(px(32.)).flex().items_center()
                    .child(Input::new(&self.crew.search).appearance(false).aria_label(format!("搜索{noun}")).w_full().text_size(px(13.5)))))
            .child(div().flex_1())
            .child(small(format!("{} 个{noun}", if query.is_empty() { total } else { shown })));
        let list = if tiles.is_empty() {
            let label = if total == 0 { format!("还没有{noun}") } else { format!("没有匹配的{noun}") };
            div().w_full().py(px(52.)).px(px(8.)).text_center().text_color(color(theme::MUTED)).child(label).into_any_element()
        } else {
            // CSS grid rows: every tile in a row takes the tallest one's height.
            let mut rows = vec![];
            let mut tiles = tiles.into_iter().peekable();
            while tiles.peek().is_some() {
                let row: Vec<AnyElement> = tiles.by_ref().take(columns).collect();
                rows.push(div().flex().flex_row().w_full().gap(px(gap)).children(row));
            }
            v_flex().w_full().gap(px(gap)).children(rows).into_any_element()
        };
        let _ = window;
        let project = if tab == 0 { self.render_project_agents(columns, tile, gap, cx) } else { None };
        v_flex().child(head).child(search).child(div().mt(px(20.)).child(list)).children(project).into_any_element()
    }

    fn role_tile(&self, role: &data::Role, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let id = role.id.clone();
        let key = SharedString::from(format!("crew-role-{}", role.id));
        let edit = id.clone();
        let open = v_flex().id(SharedString::from(format!("{key}-open"))).group(key.clone()).w_full().flex_1().gap(px(13.)).rounded(px(6.))
            .tab_index(0).role(Role::Button).aria_label(format!("编辑 {}", role.name)).cursor_pointer()
            .child(h_flex().w_full().gap(px(9.)).child(pic(glyph(role.glyph), hue(role.hue), false))
                .child(div().min_w_0().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                    .group_hover(key.clone(), |style| style.text_color(color(theme::ACCENT_TEXT))).child(role.name.clone()))
                .child(version(role.version)))
            .child(div().text_size(px(13.)).line_height(relative(1.65)).text_color(color(theme::TEXT_2)).child(role.desc.clone()))
            .on_click(cx.listener(move |this, _, window, cx| this.edit_role(Some(edit.clone()), window, cx)));
        let summary = h_flex().flex_1().min_w_0().gap(px(5.)).text_size(px(12.5)).text_color(color(theme::MUTED))
            .children(AgentKind::from_id(&role.engine).map(|agent| agents::mark(agent.setup(), 14.)))
            .child(div().min_w_0().truncate().child(format!("{} · {}{}", engine_name(&role.engine), role.access.label(), if role.auto { " · 可自动调用" } else { "" })));
        tile_box(width).child(open)
            .child(tile_footer().child(summary)
                .child(action(SharedString::from(format!("{key}-chat")), "对话", Some(Lucide::MessageSquare), Kind::Ghost, true)
                    .on_click(cx.listener(move |this, _, window, cx| this.crew_direct(&id, window, cx))))
                .child(action(SharedString::from(format!("{key}-use")), "委派", None, Kind::Plain, true)
                    .on_click({
                        let id = role.id.clone();
                        cx.listener(move |this, _, window, cx| this.crew_use(&id, false, window, cx))
                    })))
            .into_any_element()
    }

    fn team_tile(&self, library: &Library, team: &Team, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let key = SharedString::from(format!("crew-team-{}", team.id));
        let fixed = team.how == How::Flow;
        let members: Vec<&data::Role> = team.pins().iter().filter_map(|pin| library.role(pin)).collect();
        let edit = team.id.clone();
        let open = v_flex().id(SharedString::from(format!("{key}-open"))).group(key.clone()).w_full().flex_1().gap(px(13.)).rounded(px(6.))
            .tab_index(0).role(Role::Button).aria_label(format!("编辑 {}", team.name)).cursor_pointer()
            .child(h_flex().w_full().gap(px(9.)).child(team_pic(team.how, false))
                .child(div().min_w_0().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                    .group_hover(key.clone(), |style| style.text_color(color(theme::ACCENT_TEXT))).child(team.name.clone()))
                .child(version(team.version)))
            .child(div().text_size(px(13.)).line_height(relative(1.65)).text_color(color(theme::TEXT_2)).child(member_names(library, team)))
            .child(h_flex().gap(px(9.)).children(members.iter().take(6).map(|role| pic(glyph(role.glyph), hue(role.hue), true))))
            .on_click(cx.listener(move |this, _, window, cx| this.edit_team(Some(edit.clone()), window, cx)));
        let size = if fixed { format!("{} 个阶段", team.steps.len()) } else { format!("{} 位成员", team.members.len()) };
        let id = team.id.clone();
        tile_box(width).child(open)
            .child(tile_footer()
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(color(theme::MUTED))
                    .child(format!("{} · {size} · 最多 {} 项并行", team.how.label(), team.limit)))
                .child(action(SharedString::from(format!("{key}-use")), "委派", None, Kind::Plain, true)
                    .on_click(cx.listener(move |this, _, window, cx| this.crew_use(&id, true, window, cx)))))
            .into_any_element()
    }

    fn render_runs(&self, tiny: bool, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.crew.runs.busy();
        let head = h_flex().gap(px(9.)).mb(px(28.)).flex_wrap()
            .child(v_flex().flex_1().min_w_0()
                .child(div().text_size(px(22.)).line_height(px(33.)).font_weight(FontWeight::SEMIBOLD).child("运行中心"))
                .child(div().mt(px(6.)).text_size(px(13.5)).line_height(relative(1.65)).text_color(color(theme::MUTED))
                    .child("跟踪各个对话里的委派，处理审批、中断和未交付的结果。")))
            .child(action("crew-delegate", "新建委派", Some(Lucide::Plus), Kind::Primary, false)
                .on_click(cx.listener(|this, _, window, cx| this.crew_delegate(window, cx))));
        let filter = self.crew.run_filter;
        let row = h_flex().flex_wrap().gap(px(9.))
            .child(segment("crew-run-filter", &RUN_FILTERS, filter, cx.listener(|this, index: &usize, _, cx| {
                this.crew.run_filter = *index;
                cx.notify();
            })))
            .child(div().flex_1())
            .child(small(format!("{busy} 个名额占用中")));
        let list = div().mt(px(14.)).child(self.render_run_list(tiny, cx));
        v_flex().child(head).child(row).child(list).into_any_element()
    }

    /// Opens a chat with one agent; the conversation runs on its engine and model.
    fn crew_direct(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(role) = self.crew.library.as_ref().and_then(|library| library.newest_role(id)).cloned() else { return };
        self.crew_draft(crate::crew_run::Plan::direct(role), false, window, cx);
    }

    fn crew_use(&mut self, id: &str, team: bool, window: &mut Window, cx: &mut Context<Self>) {
        if team { return self.crew_use_team(id, false, window, cx); }
        let Some(role) = self.crew.library.as_ref().and_then(|library| library.newest_role(id)).cloned() else { return };
        self.crew_draft(crate::crew_run::Plan::roles(vec![role], false), false, window, cx);
    }

    pub(super) fn crew_use_team(&mut self, id: &str, trial: bool, window: &mut Window, cx: &mut Context<Self>) {
        let plan = self.crew.library.as_ref().and_then(|library| {
            let team = library.teams().into_iter().find(|team| team.id == id)?;
            crate::crew_run::Plan::team(library, team)
        });
        match plan {
            Some(plan) => self.crew_draft(plan, trial, window, cx),
            None => window.push_notification("团队成员的版本已不存在，请重新编辑团队", cx),
        }
    }

    /// 新建委派: pick members for the current conversation, or a new one when it is busy or a group chat.
    fn crew_delegate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_crew(window, cx);
        let current = self.focused_session(cx);
        if current.as_ref().is_none_or(|session| session.read(cx).group.is_some() || session.read(cx).status() != Status::Idle) {
            self.new_chat(None, window, cx);
        }
        if let Some(session) = self.focused_session(cx) { self.crew_picker(session, window, cx); }
    }
}

/// A project agent as a role, on a Claude model that exists, or the default one.
pub(super) fn claude_role(agent: &data::project::Agent, cx: &App) -> data::Role {
    let mut role = agent.role();
    let alias = role.model.to_lowercase();
    let model = AgentKind::from_id("claude").and_then(|claude| crate::group::Group::models_for(claude, cx).into_iter()
        .find(|model| !alias.is_empty() && model.id.to_lowercase().contains(&alias)));
    match model {
        Some(model) => { role.model = model.id; role.provider = model.provider; }
        None => { role.model.clear(); role.provider.clear(); }
    }
    role
}

// ---------------------------------------------------------------------------
// Shared pieces in the prototype's `.ma-*` style
// ---------------------------------------------------------------------------

pub(super) fn hue(hue: Hue) -> theme::Tone {
    match hue {
        Hue::Blue => theme::BLUE,
        Hue::Violet => VIOLET,
        Hue::Teal => TEAL,
        Hue::Orange => theme::ORANGE,
        Hue::Green => theme::GREEN,
        Hue::Slate => theme::SLATE,
    }
}

pub(super) fn glyph(glyph: Glyph) -> Lucide {
    match glyph {
        Glyph::Bot => Lucide::Bot,
        Glyph::FileText => Lucide::FileText,
        Glyph::Flask => Lucide::FlaskConical,
        Glyph::Key => Lucide::Key,
        Glyph::Braces => Lucide::Braces,
        Glyph::Pen => Lucide::SquarePen,
        Glyph::Columns => Lucide::Columns3,
        Glyph::Sparkle => Lucide::Sparkle,
    }
}

/// `.ma-pic`: a tinted square with the role's icon.
pub(super) fn pic(icon: Lucide, tone: theme::Tone, mini: bool) -> gpui_kit::Div {
    let (size, round, glyph) = if mini { (26., 8., 15.) } else { (36., 11., 19.) };
    h_flex().flex_none().size(px(size)).justify_center().rounded(px(round)).bg(alpha(tone, 0.12)).text_color(color(tone))
        .child(Icon::new(icon).size(px(glyph)))
}

pub(super) fn team_pic(how: How, mini: bool) -> gpui_kit::Div {
    if how == How::Flow { pic(Lucide::GitFork, VIOLET, mini) } else { pic(Lucide::Users, theme::BLUE, mini) }
}

/// `.ma-version`
pub(super) fn version(version: u32) -> gpui_kit::Div { tag(format!("v{version}")) }

/// `.ma-version` holding any short label.
pub(super) fn tag(label: impl Into<SharedString>) -> gpui_kit::Div {
    div().flex_none().px(px(5.)).py(px(2.)).rounded(px(5.)).bg(color(theme::SIDE)).border_1().border_color(color(theme::LINE_SOFT))
        .font_family("IBM Plex Mono").text_size(px(11.)).line_height(px(13.)).text_color(color(theme::MUTED)).child(label.into())
}

fn badge(label: String) -> gpui_kit::Div {
    div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(alpha(theme::ACCENT, 0.10)).text_color(color(theme::ACCENT_TEXT))
        .text_size(px(11.)).line_height(px(15.)).child(label)
}

/// Rounds a row's outer corners to sit inside a 14px bordered list, since
/// clipping is rectangular and a hover or focus fill would show past the curve.
pub(super) fn ends<E: gpui_kit::Styled + gpui_kit::prelude::FluentBuilder>(row: E, first: bool, last: bool) -> E {
    row.when(first, |row| row.rounded_t(px(13.))).when(last, |row| row.rounded_b(px(13.)))
}

pub(super) fn small(label: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_size(px(12.5)).line_height(relative(1.65)).text_color(color(theme::MUTED)).child(label.into())
}

/// `.ma-note`, or `.ma-note.caution` with the warning icon.
pub(super) fn note(text: impl Into<SharedString>, caution: bool, icon: Lucide) -> gpui_kit::Div {
    h_flex().flex_none().items_start().gap(px(8.)).px(px(12.)).py(px(11.)).rounded(px(9.))
        .bg(if caution { alpha(theme::ACCENT, 0.10) } else { color(PAPER) })
        .text_size(px(12.5)).line_height(relative(1.65)).text_color(color(theme::TEXT_2))
        .child(Icon::new(if caution { Lucide::TriangleAlert } else { icon }).size(px(14.)).flex_none().mt(px(3.))
            .text_color(color(if caution { theme::ACCENT_TEXT } else { theme::MUTED })))
        .child(div().flex_1().min_w_0().child(text.into()))
}

fn tile_box(width: f32) -> gpui_kit::Div {
    v_flex().w(px(width)).min_w_0().p(px(18.)).gap(px(12.)).rounded(px(14.)).border_1().border_color(color(theme::LINE))
        .bg(color(theme::MAIN)).overflow_hidden().hover(|style| style.border_color(color(theme::BORDER_HOVER)))
}

fn tile_footer() -> gpui_kit::Div {
    h_flex().w_full().gap(px(5.)).mt(px(4.)).pt(px(13.)).border_t_1().border_color(color(theme::LINE_SOFT))
}

#[derive(Clone, Copy, PartialEq, Eq)]
/// `Danger` is the prototype's `.b.ghost.danger`, `Risky` its bordered `.b.danger`.
pub(super) enum Kind { Plain, Primary, Ghost, Danger, Risky }

/// The prototype's `.b` button, `.sm` when `small`.
pub(super) fn action(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: Option<Lucide>, kind: Kind, small: bool) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let label = label.into();
    let button = h_flex().id(id).test_support().flex_none().h(px(if small { 26. } else { 32. })).px(px(if small { 10. } else { 14. }))
        .gap(px(if small { 6. } else { 8. })).rounded(px(if small { 7. } else { 9. })).border_1()
        .text_size(px(if small { 12. } else { 13.5 })).font_weight(FontWeight::MEDIUM).whitespace_nowrap().cursor_pointer()
        .tab_index(0).role(Role::Button).aria_label(label.clone())
        .focus_visible(|style| style.border_color(alpha(theme::ACCENT, 0.6)))
        .children(icon.map(|icon| Icon::new(icon).size(px(if small { 13. } else { 14. }))))
        .child(label);
    match kind {
        Kind::Plain => button.bg(color(theme::RAISED)).border_color(color(theme::LINE)).text_color(color(theme::TEXT_2))
            .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(theme::BORDER_HOVER))),
        Kind::Primary => button.bg(color(theme::ACCENT)).border_color(color(theme::ACCENT)).text_color(color(theme::ACCENT_INK))
            .hover(|style| style.bg(color(0xf6c058))),
        Kind::Ghost => button.border_color(gpui_kit::transparent_black()).text_color(color(theme::MUTED))
            .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2))),
        Kind::Danger => button.border_color(gpui_kit::transparent_black()).text_color(color(theme::MUTED))
            .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::RED))),
        Kind::Risky => button.bg(color(theme::RAISED)).border_color(color(theme::LINE)).text_color(color(theme::TEXT_2))
            .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(theme::BORDER_HOVER)).text_color(color(theme::RED))),
    }
}

/// `.ma-seg`: pressed buttons in a tray.
pub(super) fn segment(id: &'static str, labels: &[&'static str], selected: usize,
    pick: impl Fn(&usize, &mut Window, &mut App) + 'static) -> gpui_kit::Div {
    let pick = Rc::new(pick);
    h_flex().p(px(3.)).gap(px(2.)).rounded(px(9.)).bg(color(theme::SIDE)).max_w_full()
        .children(labels.iter().enumerate().map(|(index, label)| {
            let on = index == selected;
            let pick = pick.clone();
            div().id((id, index)).test_support().flex_1().px(px(11.)).h(px(27.)).flex().items_center().justify_center().rounded(px(7.))
                .tab_index(0).role(Role::Button).aria_label(*label).aria_selected(on)
                .text_size(px(12.5)).whitespace_nowrap().cursor_pointer()
                .text_color(color(if on { theme::TEXT } else { theme::MUTED }))
                .when(on, |button| button.bg(color(theme::RAISED)).font_weight(FontWeight::MEDIUM)
                    .shadow(vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.07), offset: point(px(0.), px(1.)), blur_radius: px(4.), spread_radius: px(0.), inset: false }]))
                .hover(|style| style.text_color(color(theme::TEXT)))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                .child(*label)
                .on_click(move |_, window, cx| pick(&index, window, cx))
        }))
}

/// Focus handles for one `.ma-in` select.
#[derive(Clone)]
pub(super) struct Slot { trigger: FocusHandle, menu: FocusHandle, highlight: Highlight }

impl Slot {
    pub(super) fn new(cx: &mut App) -> Self {
        Self { trigger: cx.focus_handle().tab_index(0).tab_stop(true), menu: cx.focus_handle(), highlight: Highlight::tabbable() }
    }
}

/// `select.ma-in`: a field-styled trigger opening a list of choices.
pub(super) fn select(id: impl Into<ElementId>, labels: Vec<SharedString>, selected: usize, disabled: bool, slot: &Slot,
    set: impl Fn(usize, &mut Window, &mut App) + 'static) -> AnyElement {
    let id = id.into();
    let title = labels.get(selected).cloned().unwrap_or_default();
    let trigger = slot.trigger.clone();
    let face = move |open: bool| h_flex().w_full().min_w_0().min_h(px(35.)).px(px(10.)).gap(px(6.)).justify_between().rounded(px(8.)).border_1()
        .border_color(color(if open { theme::ACCENT } else { theme::LINE })).bg(color(PAPER))
        .text_size(px(13.)).font_weight(FontWeight::NORMAL).text_color(color(theme::TEXT))
        .child(div().min_w_0().truncate().child(title.clone()))
        .child(Icon::new(Lucide::ChevronDown).size(px(14.)).flex_none().text_color(color(theme::MUTED)));
    if disabled {
        return face(false).opacity(0.43).into_any_element();
    }
    let set = Rc::new(set);
    let entries = labels.into_iter().enumerate().map(|(index, label)| {
        let set = set.clone();
        Entry::Item(Item::choice(label, index == selected, move |window, cx| { set(index, window, cx); window.refresh(); }))
    }).collect();
    let trigger_id = SharedString::from(format!("{id:?}-trigger"));
    menu::action_menu(id, &slot.menu, &slot.highlight, move |open| {
        div().id(trigger_id).w_full().track_focus(&trigger).role(Role::Button).aria_expanded(open).cursor_pointer()
            .focus_visible(|style| style.rounded(px(8.)).border_1().border_color(color(theme::ACCENT)))
            .child(face(open)).into_any_element()
    }, entries).into_any_element()
}

/// `select.ma-in` with `<optgroup>`s: picks `(group, item)`.
pub(super) fn grouped_select(id: impl Into<ElementId>, groups: Vec<(SharedString, Vec<SharedString>)>, selected: (usize, usize), slot: &Slot,
    set: impl Fn((usize, usize), &mut Window, &mut App) + 'static) -> AnyElement {
    let id = id.into();
    let title = groups.get(selected.0).and_then(|(_, items)| items.get(selected.1)).cloned().unwrap_or_default();
    let trigger = slot.trigger.clone();
    let face = move |open: bool| h_flex().w_full().min_w_0().min_h(px(35.)).px(px(10.)).gap(px(6.)).justify_between().rounded(px(8.)).border_1()
        .border_color(color(if open { theme::ACCENT } else { theme::LINE })).bg(color(PAPER))
        .text_size(px(13.)).font_weight(FontWeight::NORMAL).text_color(color(theme::TEXT))
        .child(div().min_w_0().truncate().child(title.clone()))
        .child(Icon::new(Lucide::ChevronDown).size(px(14.)).flex_none().text_color(color(theme::MUTED)));
    if groups.iter().all(|(_, items)| items.is_empty()) {
        return face(false).opacity(0.43).into_any_element();
    }
    let set = Rc::new(set);
    let mut entries = vec![];
    for (group, (header, items)) in groups.into_iter().enumerate() {
        entries.push(Entry::Header(header));
        for (index, label) in items.into_iter().enumerate() {
            let set = set.clone();
            entries.push(Entry::Item(Item::choice(label, (group, index) == selected, move |window, cx| { set((group, index), window, cx); window.refresh(); })));
        }
    }
    let trigger_id = SharedString::from(format!("{id:?}-trigger"));
    menu::action_menu(id, &slot.menu, &slot.highlight, move |open| {
        div().id(trigger_id).w_full().track_focus(&trigger).role(Role::Button).aria_expanded(open).cursor_pointer()
            .focus_visible(|style| style.rounded(px(8.)).border_1().border_color(color(theme::ACCENT)))
            .child(face(open)).into_any_element()
    }, entries).into_any_element()
}

pub(super) fn engine_name(id: &str) -> String {
    AgentKind::from_id(id).map_or_else(|| id.to_owned(), |agent| agent.setup().name.to_owned())
}

fn member_names(library: &Library, team: &Team) -> String {
    team.pins().iter().filter_map(|pin| library.role(pin)).map(|role| role.name.as_str()).collect::<Vec<_>>().join("、")
}

/// The newest revision of each role id in `pins`, in order, skipping unknown ones.
#[allow(dead_code)]
pub(super) fn newest(library: &Library, pins: &[Pin]) -> Vec<data::Role> {
    pins.iter().filter_map(|pin| library.newest_role(&pin.id).cloned()).collect()
}
