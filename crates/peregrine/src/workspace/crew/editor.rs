//! 新建 / 编辑智能体 and 新建 / 编辑团队 dialogs (`.ma-modal`).

use super::*;
use crate::crew::{Access, Scope, Seat, Stage, Tools};
use crate::group::Group;
use super::ask::{Ask, Asking};
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::{Textarea, TextareaState};

const LIMITS: [u8; 6] = [1, 2, 3, 4, 5, 6];
const TIMEOUTS: [u16; 4] = [5, 10, 15, 30];

/// Opens `view` as a `.ma-modal` of `width`, then focuses `focus`.
pub(super) fn open<V: Render>(view: Entity<V>, width: f32, focus: FocusHandle, window: &mut Window, cx: &mut App) {
    let child = view.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let room = f32::from(window.viewport_size().width) - 24.;
        dialog.centered().width(px(width.min(room))).entrance(DialogEntrance::Fade).close_button(false)
            .p_0().rounded(px(17.)).bg(color(theme::MAIN)).border_1().border_color(color(theme::LINE)).overflow_hidden()
            .on_ok(|_, _, _| false)
            .child(child.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

/// The modal's header, scrolling body, error line and footer.
pub(super) fn frame(id: &'static str, title: impl Into<SharedString>, focus: &FocusHandle, body: gpui_kit::Div, error: Option<SharedString>,
    footer: gpui_kit::Div, window: &Window) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    frame_scrolled(id, title, focus, body, error, footer, None, window)
}

/// [`frame`] whose body follows `scroll`, to bring new output into view.
#[allow(clippy::too_many_arguments)]
pub(super) fn frame_scrolled(id: &'static str, title: impl Into<SharedString>, focus: &FocusHandle, body: gpui_kit::Div, error: Option<SharedString>,
    footer: gpui_kit::Div, scroll: Option<&ScrollHandle>, window: &Window) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let narrow = window.viewport_size().width <= px(510.);
    let tall = (window.viewport_size().height - px(48.)).max(px(200.));
    v_flex().id(id).test_support().track_focus(focus).max_h(tall).min_h_0().w_full().text_size(px(13.5)).line_height(relative(1.5))
        .text_color(color(theme::TEXT))
        .child(h_flex().flex_none().gap(px(9.)).px(px(20.)).py(px(16.)).border_b_1().border_color(color(theme::LINE_SOFT))
            .child(div().flex_1().min_w_0().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(title.into()))
            .child(icon_button(SharedString::from(format!("{id}-close")), Lucide::X, 28.).test_support().tab_index(0).role(Role::Button)
                .aria_label("关闭").on_click(|_, window, cx| window.close_dialog(cx))))
        .child(div().id(SharedString::from(format!("{id}-body"))).flex_1().min_h_0().overflow_y_scroll()
            .when_some(scroll, |body, scroll| body.track_scroll(scroll))
            .child(body.px(px(if narrow { 15. } else { 21. })).py(px(if narrow { 15. } else { 18. })).gap(px(15.))))
        .children(error.map(|error| div().flex_none().px(px(20.)).py(px(9.)).bg(alpha(theme::RED, 0.10)).text_color(color(theme::RED))
            .text_size(px(12.5)).child(error)))
        .child(footer.flex_none().flex_wrap().justify_end().gap(px(9.)).px(px(if narrow { 12. } else { 20. })).py(px(if narrow { 12. } else { 16. }))
            .border_t_1().border_color(color(theme::LINE_SOFT)))
}

/// `.ma-field`: a label above its control.
pub(super) fn field(label: &'static str, control: impl IntoElement) -> gpui_kit::Div {
    v_flex().flex_1().min_w_0().gap(px(6.)).text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT_2))
        .child(label).child(control)
}

/// `.ma-duo`: two fields side by side, stacked below 510px.
pub(super) fn duo(first: impl IntoElement, second: impl IntoElement, window: &Window) -> gpui_kit::Div {
    if window.viewport_size().width <= px(510.) { v_flex().gap(px(12.)).child(first).child(second) }
    else { h_flex().items_start().gap(px(12.)).child(first).child(second) }
}

/// `input.ma-in`
pub(super) fn line_input(input: &Entity<InputState>, label: &'static str, window: &Window, cx: &App) -> gpui_kit::Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    h_flex().w_full().min_w_0().min_h(px(35.)).px(px(4.)).rounded(px(8.)).border_1()
        .border_color(color(if focused { theme::ACCENT } else { theme::LINE })).bg(color(PAPER))
        .when(focused, |field| field.shadow(vec![ring()]))
        .child(Input::new(input).appearance(false).aria_label(label).flex_1().min_w_0().text_size(px(13.)).font_weight(FontWeight::NORMAL))
}

/// `textarea.ma-in`. The hint is drawn here so a long one wraps like the
/// prototype's; the text field's own placeholder stays on one line.
pub(super) fn area_input(input: &Entity<TextareaState>, label: &'static str, hint: impl Into<SharedString>, rows: f32, window: &Window, cx: &App) -> gpui_kit::Div {
    let state = input.read(cx);
    let focused = state.focus_handle(cx).is_focused(window);
    let empty = state.value().is_empty();
    div().relative().w_full().min_w_0().rounded(px(8.)).border_1()
        .border_color(color(if focused { theme::ACCENT } else { theme::LINE })).bg(color(PAPER))
        .when(focused, |field| field.shadow(vec![ring()]))
        .child(Textarea::new(input).appearance(false).aria_label(label).w_full().h(px(rows * 20.15 + 18.))
            .text_size(px(13.)).font_weight(FontWeight::NORMAL))
        .when(empty, |field| field.child(div().absolute().top_0().left_0().right_0().pl(px(10.)).pr(px(22.)).py(px(8.))
            .text_size(px(13.)).line_height(px(18.)).text_color(color(theme::MUTED)).whitespace_normal().child(hint.into())))
}

fn ring() -> BoxShadow {
    BoxShadow { color: alpha(theme::ACCENT, 0.10), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false }
}

/// A 15px checkbox drawn like the prototype's native one.
pub(super) fn tick(on: bool) -> gpui_kit::Div {
    h_flex().size(px(15.)).flex_none().justify_center().rounded(px(4.)).border_1()
        .border_color(color(if on { theme::ACCENT } else { theme::BORDER_HOVER }))
        .bg(color(if on { theme::ACCENT } else { theme::MAIN }))
        .when(on, |tick| tick.child(Icon::new(Lucide::Check).size(px(11.)).text_color(color(theme::ACCENT_INK))))
}

/// `.ma-check`: a labelled checkbox.
pub(super) fn check(id: impl Into<ElementId>, on: bool, label: impl Into<SharedString>, toggle: impl Fn(&mut Window, &mut App) + 'static) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let label = label.into();
    h_flex().id(id).test_support().gap(px(9.)).py(px(5.)).text_size(px(13.)).font_weight(FontWeight::NORMAL).text_color(color(theme::TEXT_2))
        .tab_index(0).role(Role::CheckBox).aria_label(label.clone()).aria_toggled(if on { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False }).cursor_pointer().rounded(px(5.))
        .focus_visible(|style| style.bg(color(theme::HOVER)))
        .child(tick(on)).child(label)
        .on_click(move |_, window, cx| toggle(window, cx))
}

/// `.ma-row` details: a bold title over a small line.
pub(super) fn details(title: impl Into<SharedString>, sub: impl Into<SharedString>) -> gpui_kit::Div {
    v_flex().flex_1().min_w_0()
        .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).text_size(px(13.5)).child(title.into()))
        .child(div().min_w_0().truncate().text_size(px(12.5)).line_height(relative(1.65)).text_color(color(theme::MUTED)).child(sub.into()))
}

/// Engines a role may run on, and the models each one lists.
fn engines(current: &str, cx: &App) -> Vec<(AgentKind, Vec<agent_core::ModelInfo>)> {
    let host = cx.global::<AgentHost>();
    AgentKind::all().into_iter()
        .filter(|agent| !agent.is_plugin() && (host.usable(*agent) || agent.descriptor().id == current))
        .map(|agent| (agent, Group::models_for(agent, cx)))
        .collect()
}

fn model_title(model: &agent_core::ModelInfo) -> SharedString {
    if model.name.trim().is_empty() { model.id.clone().into() } else { model.name.clone().into() }
}

/// What the editors show for a role's model.
pub(super) fn model_label(role: &data::Role, cx: &App) -> String {
    if role.model.is_empty() { return "默认模型".into(); }
    AgentKind::from_id(&role.engine).and_then(|agent| Group::models_for(agent, cx).into_iter()
        .find(|model| model.id == role.model && (role.provider.is_empty() || model.provider == role.provider)))
        .map_or_else(|| role.model.clone(), |model| model_title(&model).to_string())
}

// ---------------------------------------------------------------------------
// 新建 / 编辑智能体
// ---------------------------------------------------------------------------

pub(super) struct RoleEditor {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    role: data::Role,
    name: Entity<InputState>,
    desc: Entity<InputState>,
    task: Entity<TextareaState>,
    engines: Vec<(AgentKind, Vec<agent_core::ModelInfo>)>,
    engine: usize,
    model: usize,
    slots: [Slot; 5],
    error: Option<SharedString>,
    /// Opened from 用 AI 起草: titled 审核智能体草稿 until saved.
    generated: bool,
    /// The last 试跑样例 reply, or the run in progress.
    trial: Option<SharedString>,
    ask: Option<Ask>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Asking for RoleEditor {
    fn asking(&mut self) -> &mut Option<Ask> { &mut self.ask }
}

impl RoleEditor {
    fn engine_models(&self) -> &[agent_core::ModelInfo] { self.engines.get(self.engine).map_or(&[], |(_, models)| models) }

    /// The form as a role; 什么时候使用 falls back to the start of the instructions.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<data::Role> {
        let mut role = self.role.clone();
        role.name = self.name.read(cx).value().trim().to_owned();
        role.desc = self.desc.read(cx).value().trim().to_owned();
        role.task = self.task.read(cx).value().trim().to_owned();
        if role.name.is_empty() || role.task.is_empty() { self.fail("请填写名称和角色指令。", cx); return None; }
        if role.desc.is_empty() {
            role.desc = role.task.chars().take(48).collect();
            let desc = role.desc.clone();
            self.desc.update(cx, |input, cx| input.set_value(desc, window, cx));
        }
        Some(role)
    }

    /// 试跑样例: the role, as edited, answers once without any material.
    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask.is_some() { return; }
        let Some(role) = self.read(window, cx) else { return };
        let Some((agent, models)) = self.engines.get(self.engine) else { return self.fail("没有可用的引擎。", cx); };
        let agent = *agent;
        let model = models.get(self.model).cloned();
        let label = model.as_ref().map_or_else(|| "默认模型".to_owned(), |model| model_title(model).to_string());
        let prompt = format!("你是「{}」。\n{}\n\n这是一次试跑，没有提供任何材料。请用不超过 150 字说明拿到材料后你会怎样完成任务，\
            并按你的交付格式给一个简短示例。不要查看文件或运行命令，用纯文本回答，不要使用 Markdown。", role.name, role.task);
        let shown = label.clone();
        let done = move |this: &mut RoleEditor, reply: Result<String, String>, _: &mut Window, cx: &mut Context<RoleEditor>| {
            match reply {
                Ok(reply) => {
                    this.trial = Some(format!("试跑 · {shown}\n{}", reply.trim()).into());
                    this.scroll.scroll_to_bottom();
                }
                Err(error) => { this.trial = None; this.error = Some(format!("试跑没有完成：{error}").into()); }
            }
            cx.notify();
        };
        match Ask::start(&self.owner, agent, model, prompt, window, cx, done) {
            Ok(ask) => {
                self.ask = Some(ask);
                self.error = None;
                self.trial = Some(format!("正在试跑 · {label}…").into());
                self.scroll.scroll_to_bottom();
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut role) = self.read(window, cx) else { return };
        if role.name.chars().count() > data::NAME_MAX || role.desc.chars().count() > data::NAME_MAX {
            return self.fail("名称和使用说明最多 50 字。", cx);
        }
        if role.task.chars().count() > data::TASK_MAX { return self.fail("角色指令最多 1800 字。", cx); }
        let Some((agent, _)) = self.engines.get(self.engine) else { return self.fail("没有可用的引擎。", cx); };
        role.engine = agent.descriptor().id.to_owned();
        match self.engine_models().get(self.model) {
            Some(model) => { role.model = model.id.clone(); role.provider = model.provider.clone(); }
            None => { role.model.clear(); role.provider.clear(); }
        }
        let result = self.owner.update(cx, |workspace, cx| {
            let Some(mut next) = workspace.crew.library.clone() else { return Err("智能体配置无法读取，没有保存。".to_owned()); };
            let saved = next.publish_role(role, agent_core::now_ms()).map_err(|error| error.to_string())?;
            if !workspace.crew_commit(next, window, cx) { return Err("没有保存，请稍后重试。".to_owned()); }
            Ok(saved)
        });
        match result {
            Ok(Ok(saved)) => {
                window.close_dialog(cx);
                window.push_notification(format!("已保存 {}", saved.revision_name()), cx);
            }
            Ok(Err(error)) => self.fail(error, cx),
            Err(_) => window.close_dialog(cx),
        }
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }
}

impl Render for RoleEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let set = move |apply: fn(&mut RoleEditor, usize), index: usize, cx: &mut App| {
            this.update(cx, |editor, cx| { apply(editor, index); editor.error = None; cx.notify(); }).ok();
        };
        let engine_labels: Vec<SharedString> = self.engines.iter().map(|(agent, _)| agent.setup().name.into()).collect();
        let models = self.engine_models();
        let model_labels: Vec<SharedString> = if models.is_empty() { vec!["默认模型".into()] } else { models.iter().map(model_title).collect() };
        let pick = set.clone();
        let engine = select("crew-role-engine", engine_labels, self.engine, self.engines.is_empty(), &self.slots[0],
            move |index, _, cx| pick(|editor, index| { editor.engine = index; editor.model = 0; }, index, cx));
        let pick = set.clone();
        let model = select("crew-role-model", model_labels, self.model, models.is_empty(), &self.slots[1],
            move |index, _, cx| pick(|editor, index| editor.model = index, index, cx));
        let pick = set.clone();
        let scope = select("crew-role-scope", Scope::ALL.iter().map(|scope| scope.label().into()).collect(),
            Scope::ALL.iter().position(|scope| *scope == self.role.scope).unwrap_or(0), false, &self.slots[2],
            move |index, _, cx| pick(|editor, index| editor.role.scope = Scope::ALL[index], index, cx));
        let pick = set.clone();
        let access = select("crew-role-access", Access::ALL.iter().map(|access| access.label().into()).collect(),
            Access::ALL.iter().position(|access| *access == self.role.access).unwrap_or(0), false, &self.slots[3],
            move |index, _, cx| pick(|editor, index| {
                editor.role.access = Access::ALL[index];
                if editor.role.access == Access::Input { editor.role.tools = Tools::None; }
            }, index, cx));
        let pick = set.clone();
        let tools = select("crew-role-tools", Tools::ALL.iter().map(|tools| tools.label().into()).collect(),
            Tools::ALL.iter().position(|tools| *tools == self.role.tools).unwrap_or(0), self.role.access == Access::Input, &self.slots[4],
            move |index, _, cx| pick(|editor, index| editor.role.tools = Tools::ALL[index], index, cx));
        let memory = self.role.memory;
        let toggle = set.clone();
        let editing = self.role.version > 0;
        let body = v_flex()
            .child(field("名称", line_input(&self.name, "名称", window, cx)))
            .child(field("什么时候使用", line_input(&self.desc, "什么时候使用", window, cx)))
            .child(field("角色指令", area_input(&self.task, "角色指令", "描述职责、限制和交付要求", 4., window, cx)))
            .child(duo(field("引擎", engine), field("模型", model), window))
            .child(duo(field("可见范围", scope), field("材料权限", access), window))
            .child(field("允许使用的工具", tools))
            .child(v_flex()
                .child(check("crew-role-memory", memory, "允许读取本项目已确认的记忆",
                    move |_, cx| toggle(|editor, _| editor.role.memory = !editor.role.memory, 0, cx)))
                .child(small("不写入文件 · 不运行命令 · 不允许继续委派")))
            .map(|body| match &self.trial {
                Some(trial) => body.child(note(trial.clone(), false, Lucide::FlaskConical)),
                None => body.when(editing, |body| body.child(note("保存为新版本。已有团队和历史记录继续使用原版本。", false, Lucide::Shield))),
            });
        let title = if editing { "编辑智能体" } else if self.generated { "审核智能体草稿" } else { "新建智能体" };
        let testing = self.ask.is_some();
        let label = if editing { format!("保存为 v{}", self.role.version + 1) } else { "保存".into() };
        let footer = h_flex()
            .child(action("crew-role-test", "试跑样例", Some(Lucide::Play), Kind::Ghost, false)
                .when(testing, |button| button.opacity(0.6).cursor_default())
                .on_click(cx.listener(|editor, _, window, cx| editor.test(window, cx))))
            .child(div().flex_1())
            .child(action("crew-role-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-role-save", label, None, Kind::Primary, false)
                .on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx))));
        frame_scrolled("crew-role-editor", title, &self.focus, body, self.error.clone(), footer, Some(&self.scroll), window)
    }
}

fn refresh_role<T: 'static>(_: &mut RoleEditor, _: Entity<T>, event: &InputEvent, cx: &mut Context<RoleEditor>) {
    if matches!(event, InputEvent::Focus | InputEvent::Blur | InputEvent::Change) { cx.notify(); }
}

impl Workspace {
    pub(super) fn edit_role(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(library) = &self.crew.library else { return; };
        let role = match &id {
            Some(id) => match library.newest_role(id) { Some(role) => role.clone(), None => return },
            None => data::Role { id: data::new_id(), engine: "pi".into(), ..Default::default() },
        };
        self.open_role(role, false, window, cx);
    }

    /// The role form for `role`; `generated` titles it 审核智能体草稿.
    pub(super) fn open_role(&mut self, role: data::Role, generated: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.crew.library.is_none() { return; }
        let owner = cx.entity().downgrade();
        let fresh = role.name.is_empty();
        let view = cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx).placeholder("例如，需求审查员").default_value(role.name.clone()));
            let desc = cx.new(|cx| InputState::new(window, cx).placeholder("让主 Agent 知道什么时候找它").default_value(role.desc.clone()));
            let task = cx.new(|cx| TextareaState::new(window, cx));
            task.update(cx, |task, cx| task.set_value(role.task.clone(), window, cx));
            let engines = engines(&role.engine, cx);
            let engine = engines.iter().position(|(agent, _)| agent.descriptor().id == role.engine).unwrap_or(0);
            let model = engines.get(engine).and_then(|(_, models)| models.iter()
                .position(|model| model.id == role.model && (role.provider.is_empty() || model.provider == role.provider))).unwrap_or(0);
            let subscriptions = vec![cx.subscribe(&name, refresh_role), cx.subscribe(&desc, refresh_role), cx.subscribe(&task, refresh_role)];
            RoleEditor { owner, focus: cx.focus_handle(), role, name, desc, task, engines, engine, model,
                slots: std::array::from_fn(|_| Slot::new(cx)), error: None, generated, trial: None, ask: None, scroll: ScrollHandle::new(), _subscriptions: subscriptions }
        });
        let focus = if fresh { view.read(cx).name.read(cx).focus_handle(cx) } else { view.read(cx).focus.clone() };
        open(view, 552., focus, window, cx);
    }
}

// ---------------------------------------------------------------------------
// 新建 / 编辑团队
// ---------------------------------------------------------------------------

pub(super) struct TeamEditor {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    team: Team,
    name: Entity<InputState>,
    /// Role ids, in the order of the library.
    picked: Vec<String>,
    slots: [Slot; 3],
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl TeamEditor {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut team = self.team.clone();
        team.name = self.name.read(cx).value().trim().to_owned();
        let picked = self.picked.clone();
        let result = self.owner.update(cx, |workspace, cx| -> Result<Option<Team>, String> {
            let Some(library) = workspace.crew.library.clone() else { return Err("智能体配置无法读取，没有保存。".into()); };
            let roles: Vec<data::Role> = library.roles().into_iter().filter(|role| picked.contains(&role.id)).cloned().collect();
            if team.name.is_empty() || roles.is_empty() { return Err("请填写团队名称并选择至少一位成员。".into()); }
            if team.name.chars().count() > data::NAME_MAX { return Err("团队名称最多 50 字。".into()); }
            if library.teams().iter().any(|other| other.id != team.id && other.name == team.name) { return Err("同名团队已存在。".into()); }
            team.limit = team.limit.min(roles.len() as u8).max(1);
            if team.how == How::Flow {
                if roles.len() > data::STAGE_MAX {
                    return Err("固定流程的第一阶段最多 3 位成员。先少选几位，进入画布后再添加后续步骤。".into());
                }
                team.members.clear();
                team.limit = team.limit.min(data::STAGE_MAX as u8);
                team.steps = vec![Stage::new(roles.iter().map(|role| Seat { pin: role.pin(), task: role.task.clone(), files: false }).collect())];
                workspace.crew_flow(team, true, window, cx);
                return Ok(None);
            }
            team.members = roles.iter().map(|role| role.pin()).collect();
            let mut next = library;
            let saved = next.publish_team(team, agent_core::now_ms()).map_err(|error| error.to_string())?;
            if !workspace.crew_commit(next, window, cx) { return Err("没有保存，请稍后重试。".into()); }
            Ok(Some(saved))
        });
        match result {
            Ok(Ok(saved)) => {
                window.close_dialog(cx);
                if let Some(saved) = saved { window.push_notification(format!("已保存 {}", saved.revision_name()), cx); }
            }
            Ok(Err(error)) => { self.error = Some(error.into()); cx.notify(); }
            Err(_) => window.close_dialog(cx),
        }
    }
}

impl Render for TeamEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let roles: Vec<data::Role> = self.owner.upgrade()
            .and_then(|owner| owner.read(cx).crew.library.as_ref().map(|library| library.roles().into_iter().cloned().collect()))
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let rows = roles.iter().enumerate().map(|(index, role)| {
            let on = self.picked.contains(&role.id);
            let id = role.id.clone();
            let this = this.clone();
            ends(h_flex(), index == 0, index + 1 == roles.len()).id(("crew-team-member", index)).test_support().w_full().gap(px(12.)).px(px(16.)).py(px(13.))
                .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                .tab_index(0).role(Role::CheckBox).aria_label(role.name.clone()).aria_toggled(if on { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False }).cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER))).focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(tick(on)).child(pic(glyph(role.glyph), hue(role.hue), true))
                .child(details(role.name.clone(), format!("{} · {}", engine_name(&role.engine), model_label(role, cx))))
                .child(version(role.version))
                .on_click(move |_, _, cx| {
                    this.update(cx, |editor, cx| {
                        if let Some(at) = editor.picked.iter().position(|picked| *picked == id) { editor.picked.remove(at); }
                        else { editor.picked.push(id.clone()); }
                        editor.error = None;
                        cx.notify();
                    }).ok();
                })
        }).collect::<Vec<_>>();
        let members = if rows.is_empty() {
            div().px(px(16.)).py(px(13.)).text_color(color(theme::MUTED)).text_size(px(12.5)).child("还没有智能体。先在「我的智能体」里创建成员。").into_any_element()
        } else { v_flex().children(rows).into_any_element() };
        let set = move |apply: Box<dyn Fn(&mut TeamEditor)>, cx: &mut App| {
            this.update(cx, |editor, cx| { apply(editor); editor.error = None; cx.notify(); }).ok();
        };
        let how = self.team.how;
        let pick = set.clone();
        let how_select = select("crew-team-how", How::ALL.iter().map(|how| how.label().into()).collect(),
            How::ALL.iter().position(|item| *item == how).unwrap_or(0), false, &self.slots[0],
            move |index, _, cx| pick(Box::new(move |editor| editor.team.how = How::ALL[index]), cx));
        let pick = set.clone();
        let limit = select("crew-team-limit", LIMITS.iter().map(|limit| limit.to_string().into()).collect(),
            LIMITS.iter().position(|limit| *limit == self.team.limit).unwrap_or(1), false, &self.slots[1],
            move |index, _, cx| pick(Box::new(move |editor| editor.team.limit = LIMITS[index]), cx));
        let pick = set.clone();
        let timeout = select("crew-team-timeout", TIMEOUTS.iter().map(|minutes| format!("{minutes} 分钟").into()).collect(),
            TIMEOUTS.iter().position(|minutes| *minutes == self.team.timeout).unwrap_or(1), false, &self.slots[2],
            move |index, _, cx| pick(Box::new(move |editor| editor.team.timeout = TIMEOUTS[index]), cx));
        let body = v_flex()
            .child(field("团队名称", line_input(&self.name, "团队名称", window, cx)))
            .child(v_flex().flex_none().rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).overflow_hidden().child(members))
            .child(field("协作方式", how_select))
            .child(small(how.hint()).mt(px(-8.)))
            .child(duo(field("最多并行", limit), field("整组限时", timeout), window))
            .child(note("保存后锁定所勾选成员的当前版本。每次委派时单独确认可用材料。", false, Lucide::Shield));
        let footer = h_flex()
            .child(action("crew-team-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-team-save", if how == How::Flow { "下一步 · 编排流程" } else { "保存团队" }, None, Kind::Primary, false)
                .on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx))));
        frame("crew-team-editor", if self.team.version > 0 { "编辑团队" } else { "新建团队" }, &self.focus, body, self.error.clone(), footer, window)
    }
}

impl Workspace {
    pub(super) fn edit_team(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(library) = &self.crew.library else { return; };
        let team = match &id {
            Some(id) => match library.newest_team(id) { Some(team) => team.clone(), None => return },
            None => Team::blank(),
        };
        if team.how == How::Flow {
            self.crew_flow(team, false, window, cx);
            return;
        }
        let picked = team.members.iter().map(|pin| pin.id.clone()).collect();
        let owner = cx.entity().downgrade();
        let fresh = id.is_none();
        let view = cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx).placeholder("例如，退款审查组").default_value(team.name.clone()));
            let subscriptions = vec![cx.subscribe(&name, |_: &mut TeamEditor, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Focus | InputEvent::Blur | InputEvent::Change) { cx.notify(); }
            })];
            TeamEditor { owner, focus: cx.focus_handle(), team, name, picked, slots: std::array::from_fn(|_| Slot::new(cx)), error: None,
                _subscriptions: subscriptions }
        });
        let focus = if fresh { view.read(cx).name.read(cx).focus_handle(cx) } else { view.read(cx).focus.clone() };
        open(view, 514., focus, window, cx);
    }

}
