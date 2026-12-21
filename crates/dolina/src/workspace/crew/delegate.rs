//! Delegating from a conversation: ＋ → 委派给智能体…, the draft's `.ma-ref` chip,
//! the 确认本次委派 dialog, and the locked controls of a 直接对话.

use super::*;
use super::editor::{check, details, field, frame, open, tick};
use super::runs::{Draft, flow_icon};
use crate::crew_run::{Mode, Plan};

const KINDS: [&str; 2] = ["我的智能体", "团队"];
const SPLITS: [&str; 2] = ["指定执行 · 选中的成员都要参与", "自主调度 · 主 Agent 可以不调用"];

/// A role is offered in `project` when it is personal or saved for that project.
fn offered(role: &data::Role, project: &Path) -> bool {
    role.scope == data::Scope::Personal || role.project.as_deref().is_none_or(|saved| saved == project)
}

/// A radio dot drawn like the prototype's native one.
fn radio(on: bool) -> gpui_kit::Div {
    h_flex().size(px(15.)).flex_none().justify_center().rounded_full().border_1()
        .border_color(color(if on { theme::ACCENT } else { theme::BORDER_HOVER })).bg(color(theme::MAIN))
        .when(on, |dot| dot.child(div().size(px(7.)).rounded_full().bg(color(theme::ACCENT))))
}

// ---------------------------------------------------------------------------
// 委派给智能体
// ---------------------------------------------------------------------------

struct Picker {
    owner: WeakEntity<Workspace>,
    session: WeakEntity<Session>,
    focus: FocusHandle,
    kind: usize,
    roles: Vec<data::Role>,
    teams: Vec<(Team, String)>,
    picked: Vec<usize>,
    auto: bool,
    slot: Slot,
    error: Option<SharedString>,
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let kind = self.kind;
        let multi = kind == 0;
        let pick_kind = this.clone();
        let kinds = segment("crew-pick-kind", &KINDS, kind, move |index, _, cx| {
            pick_kind.update(cx, |picker, cx| {
                if picker.kind != *index { picker.kind = *index; picker.picked.clear(); picker.error = None; cx.notify(); }
            }).ok();
        });
        let rows: Vec<AnyElement> = if multi {
            self.roles.iter().enumerate().map(|(index, role)| {
                let on = self.picked.contains(&index);
                row(("crew-pick-role", index), index, self.roles.len(), on, true, pic(glyph(role.glyph), hue(role.hue), true),
                    details(role.name.clone(), format!("{} · {}", engine_name(&role.engine), role.desc)), role.version, &this)
            }).collect()
        } else {
            self.teams.iter().enumerate().map(|(index, (team, members))| {
                let on = self.picked.contains(&index);
                let size = if team.how == How::Flow { format!("{} 个阶段", team.steps.len()) } else { members.clone() };
                row(("crew-pick-team", index), index, self.teams.len(), on, false, team_pic(team.how, true),
                    details(team.name.clone(), format!("{} · {size}", team.how.label())), team.version, &this)
            }).collect()
        };
        let empty = rows.is_empty();
        let pick_split = this.clone();
        let body = v_flex()
            .child(kinds)
            .child(v_flex().flex_none().rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).overflow_hidden()
                .when(empty, |list| list.child(div().px(px(16.)).py(px(13.)).text_size(px(12.5)).text_color(color(theme::MUTED))
                    .child(if multi { "还没有智能体。" } else { "还没有团队。" })))
                .children(rows))
            .child(if multi {
                field("如何分工", select("crew-pick-split", SPLITS.iter().map(|label| SharedString::from(*label)).collect(), usize::from(self.auto), false, &self.slot,
                    move |index, _, cx| { pick_split.update(cx, |picker, cx| { picker.auto = index == 1; cx.notify(); }).ok(); })).into_any_element()
            } else {
                note("按团队保存的版本和协作方式执行。全员执行要求每位成员参与，主 Agent 选人可以不调用成员，固定流程按阶段执行。", false, Lucide::Shield).into_any_element()
            });
        let manage = this.clone();
        let footer = h_flex()
            .child(action("crew-pick-manage", format!("管理{}", NOUNS[kind]), Some(Lucide::SlidersVertical), Kind::Ghost, false)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let owner = manage.upgrade().map(|picker| picker.read(cx).owner.clone());
                    if let Some(owner) = owner { owner.update(cx, |this, cx| this.show_crew(kind, window, cx)).ok(); }
                }))
            .child(div().flex_1())
            .child(action("crew-pick-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-pick-apply", "放入草稿", None, Kind::Primary, false).on_click(cx.listener(|picker, _, window, cx| picker.apply(window, cx))));
        frame("crew-picker", "委派给智能体", &self.focus, body, self.error.clone(), footer, window)
    }
}

#[allow(clippy::too_many_arguments)]
fn row(id: (&'static str, usize), index: usize, count: usize, on: bool, multi: bool, icon: gpui_kit::Div, text: gpui_kit::Div, revision: u32, picker: &WeakEntity<Picker>) -> AnyElement {
    let picker = picker.clone();
    ends(h_flex(), index == 0, index + 1 == count).id(id).test_support().w_full().gap(px(12.)).px(px(16.)).py(px(13.))
        .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
        .tab_index(0).role(if multi { Role::CheckBox } else { Role::RadioButton }).aria_selected(on).cursor_pointer()
        .hover(|style| style.bg(color(theme::HOVER))).focus_visible(|style| style.bg(color(theme::HOVER)))
        .child(if multi { tick(on) } else { radio(on) }).child(icon).child(text).child(version(revision))
        .on_click(move |_, _, cx| {
            picker.update(cx, |picker, cx| {
                if multi {
                    if let Some(at) = picker.picked.iter().position(|item| *item == index) { picker.picked.remove(at); } else { picker.picked.push(index); }
                } else {
                    picker.picked = vec![index];
                }
                picker.error = None;
                cx.notify();
            }).ok();
        })
        .into_any_element()
}

impl Picker {
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picked.is_empty() {
            self.error = Some(format!("请先选择{}。", NOUNS[self.kind]).into());
            cx.notify();
            return;
        }
        let plan = if self.kind == 0 {
            let roles = self.picked.iter().filter_map(|index| self.roles.get(*index).cloned()).collect();
            Some(Plan::roles(roles, self.auto))
        } else {
            let team = self.picked.first().and_then(|index| self.teams.get(*index)).map(|(team, _)| team.clone());
            let owner = self.owner.upgrade();
            team.and_then(|team| owner.and_then(|owner| owner.read(cx).crew.library.as_ref().and_then(|library| Plan::team(library, &team))))
        };
        let Some(plan) = plan else {
            self.error = Some("团队成员的版本已不存在，请重新编辑团队。".into());
            cx.notify();
            return;
        };
        let Some(session) = self.session.upgrade() else { window.close_dialog(cx); return };
        window.close_dialog(cx);
        self.owner.update(cx, |this, cx| this.crew_attach(&session, Draft { plan, trial: false }, window, cx)).ok();
    }
}

// ---------------------------------------------------------------------------
// 确认本次委派
// ---------------------------------------------------------------------------

struct Review {
    owner: WeakEntity<Workspace>,
    session: WeakEntity<Session>,
    focus: FocusHandle,
    plan: Plan,
    trial: bool,
    text: String,
    files: Vec<PathBuf>,
    /// For each member, the files it receives.
    picks: Vec<Vec<bool>>,
    open: HashSet<usize>,
    error: Option<SharedString>,
}

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let plan = &self.plan;
        let seats: Vec<(usize, &crate::crew_run::Seat, bool)> = plan.steps.iter()
            .flat_map(|step| step.seats.iter().map(move |seat| (seat, step.share))).enumerate().map(|(index, (seat, share))| (index, seat, share)).collect();
        let head = h_flex().gap(px(9.)).w_full()
            .child(pic(flow_icon(plan.mode), VIOLET, false))
            .child(details(plan.name.clone(), format!("{} · 最多 {} 项并行 · {} 分钟", plan.mode.label(), plan.limit, plan.timeout)))
            .children(plan.version().map(version));
        let follows = !self.trial && plan.seats().any(|seat| seat.role.access == data::Access::Inherit);
        let about = if follows { "跟随主会话的成员可在当前权限内执行任务，审批由你处理。" }
            else if plan.mode == Mode::Auto { "主 Agent 可从候选人里挑选，也可以独立作答。" } else { "每位成员只收到任务和下列材料，结果返回当前对话。" };
        let rows = seats.iter().map(|(index, seat, share)| {
            let index = *index;
            let open = self.open.contains(&index);
            let picks = self.picks.get(index).cloned().unwrap_or_default();
            let count = picks.iter().filter(|on| **on).count();
            let toggle = this.clone();
            let summary = ends(h_flex(), index == 0, index + 1 == seats.len() && !open).id(("crew-review-member", index)).test_support().w_full().gap(px(12.)).px(px(16.)).py(px(13.))
                .tab_index(0).role(Role::Button).aria_label(seat.role.name.clone()).aria_expanded(open).cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER))).focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(pic(glyph(seat.role.glyph), hue(seat.role.hue), true))
                .child(details(seat.role.name.clone(), format!("{} · {}", engine_name(&seat.role.engine), super::editor::model_label(&seat.role, cx))))
                .child(small(if self.files.is_empty() { "仅任务描述".to_owned() } else { format!("{count} 份材料") }))
                .child(Icon::new(if open { Lucide::ChevronUp } else { Lucide::ChevronDown }).size(px(14.)).flex_none())
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |review, cx| {
                        if !review.open.remove(&index) { review.open.insert(index); }
                        cx.notify();
                    }).ok();
                });
            let task = if seat.task.trim().is_empty() { seat.role.task.clone() } else { seat.task.clone() };
            let detail = open.then(|| v_flex().px(px(16.)).pb(px(14.)).gap(px(15.))
                .child(div().text_size(px(12.5)).line_height(relative(1.65)).text_color(color(theme::MUTED)).whitespace_normal().child(task))
                .children(self.files.iter().enumerate().map(|(file, path)| {
                    let on = picks.get(file).copied().unwrap_or(true);
                    let flip = this.clone();
                    let name = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
                    v_flex()
                        .child(check(SharedString::from(format!("crew-review-file-{index}-{file}")), on, name, move |_, cx| {
                            flip.update(cx, |review, cx| {
                                if let Some(slot) = review.picks.get_mut(index).and_then(|picks| picks.get_mut(file)) { *slot = !*slot; }
                                review.error = None;
                                cx.notify();
                            }).ok();
                        }))
                        .child(small(path.display().to_string()))
                }))
                .when(*share, |detail| detail.child(note("额外接收前一步的结论。", true, Lucide::Shield))));
            v_flex().w_full().when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT))).child(summary).children(detail)
        }).collect::<Vec<_>>();
        let tightened = !follows && plan.seats().any(|seat| seat.role.memory || seat.role.access != data::Access::Input);
        let body = v_flex()
            .child(head)
            .child(note(about, false, Lucide::Shield))
            .child(v_flex().flex_none().rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).overflow_hidden().children(rows))
            .when(tightened, |body| body.child(note("本次收紧为仅指定输入，记忆和项目工具均关闭。", true, Lucide::Shield)));
        let label = if self.trial { "开始试运行" } else { "确认发送" };
        let footer = h_flex()
            .child(action("crew-review-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-review-start", label, Some(Lucide::Play), Kind::Primary, false).on_click(cx.listener(|review, _, window, cx| review.start(window, cx))));
        let title = if self.trial { "试运行流程" } else if plan.mode == Mode::Direct { "确认角色与材料" } else { "确认本次委派" };
        frame("crew-review", title, &self.focus, body, self.error.clone(), footer, window)
    }
}

impl Review {
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.files.is_empty() && self.picks.iter().any(|picks| !picks.iter().any(|on| *on)) {
            self.error = Some("每位成员至少需要一份材料，或取消后移除该成员。".into());
            cx.notify();
            return;
        }
        let mut plan = self.plan.clone();
        let mut index = 0;
        for step in &mut plan.steps {
            for seat in &mut step.seats {
                let picks = self.picks.get(index).cloned().unwrap_or_default();
                seat.files = !self.files.is_empty();
                seat.sources = Some(picks.iter().enumerate().filter(|(_, on)| **on).map(|(file, _)| file).collect());
                if self.trial || seat.role.access != data::Access::Inherit {
                    seat.role.access = data::Access::Input;
                    seat.role.memory = false;
                }
                index += 1;
            }
        }
        let Some(session) = self.session.upgrade() else { window.close_dialog(cx); return };
        let (text, files) = (self.text.clone(), self.files.clone());
        window.close_dialog(cx);
        self.owner.update(cx, |this, cx| this.crew_send(&session, plan, text, files, window, cx)).ok();
    }
}

// ---------------------------------------------------------------------------
// Workspace side
// ---------------------------------------------------------------------------

impl Workspace {
    /// ＋ → 委派给智能体…, optionally with the current choice selected.
    pub(crate) fn crew_picker(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(library) = &self.crew.library else {
            window.push_notification("智能体配置无法读取", cx);
            return;
        };
        if session.read(cx).group.is_some() { return; }
        let project = session.read(cx).project().to_path_buf();
        let roles: Vec<data::Role> = library.roles().into_iter().filter(|role| offered(role, &project)).cloned().collect();
        let teams: Vec<(Team, String)> = library.teams().into_iter().map(|team| (team.clone(), member_names(library, team))).collect();
        let current = self.crew.runs.drafts.get(&session.entity_id()).map(|draft| draft.plan.clone());
        let (kind, picked, auto) = match &current {
            Some(plan) if plan.team.is_some() => (1, teams.iter().position(|(team, _)| Some(&team.id) == plan.team.as_ref().map(|(id, _)| id)).into_iter().collect(), false),
            Some(plan) => (0, plan.seats().filter_map(|seat| roles.iter().position(|role| role.id == seat.role.id)).collect(), plan.mode == Mode::Auto),
            None => (0, vec![], false),
        };
        let owner = cx.entity().downgrade();
        let weak = session.downgrade();
        let view = cx.new(|cx| Picker { owner, session: weak, focus: cx.focus_handle(), kind, roles, teams, picked, auto, slot: Slot::new(cx), error: None });
        let focus = view.read(cx).focus.clone();
        open(view, 520., focus, window, cx);
    }

    /// Puts a plan on `session`'s draft. A 直接对话 also moves the conversation to the role's engine and model.
    pub(super) fn crew_attach(&mut self, session: &Entity<Session>, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        if draft.plan.mode == Mode::Direct && let Some(role) = draft.plan.seats().next().map(|seat| seat.role.clone())
            && let Some(agent) = AgentKind::from_id(&role.engine)
        {
            session.update(cx, |session, cx| {
                if session.agent != agent && let Err(error) = session.pick_agent(agent, cx) { cx.emit(SessionEvent::Notify(error.into())); }
                if let Some(model) = crate::group::Group::models_for(agent, cx).into_iter()
                    .find(|model| model.id == role.model && (role.provider.is_empty() || model.provider == role.provider)) {
                    session.set_model(model, cx);
                }
                if role.access != data::Access::Inherit {
                    session.set_approval(crate::group::member_mode(agent), cx);
                }
            });
        }
        self.crew.runs.drafts.insert(session.entity_id(), draft);
        if let Some(index) = self.pane_of(session, cx) {
            self.panes[index].update(cx, |pane, cx| pane.focus_input(window, cx));
        }
        cx.notify();
    }

    /// Opens a new chat with `plan` on its draft, from the 智能体 page.
    pub(super) fn crew_draft(&mut self, plan: Plan, trial: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.crew.flow = None;
        self.close_crew(window, cx);
        self.new_chat(None, window, cx);
        let Some(session) = self.focused_session(cx) else { return };
        self.crew_attach(&session, Draft { plan, trial }, window, cx);
    }

    pub(super) fn crew_clear(&mut self, session: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.crew.runs.drafts.remove(&session);
        if let Some(index) = self.panes.iter().position(|pane| pane.read(cx).active_session().is_some_and(|active| active.entity_id() == session)) {
            self.panes[index].update(cx, |pane, cx| pane.focus_input(window, cx));
        }
        cx.notify();
    }

    /// The composer's send with a plan on the draft: confirm members and materials first.
    pub(crate) fn crew_review(&mut self, session: Entity<Session>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.crew.runs.drafts.get(&session.entity_id()).cloned() else { return };
        if text.trim().is_empty() {
            window.push_notification("请先描述任务", cx);
            return;
        }
        let files: Vec<PathBuf> = session.read(cx).draft_attachments.iter().map(|file| file.handoff_path().to_path_buf()).collect();
        let count = draft.plan.seats().count();
        let picks = vec![vec![true; files.len()]; count];
        let owner = cx.entity().downgrade();
        let weak = session.downgrade();
        let view = cx.new(|cx| Review { owner, session: weak, focus: cx.focus_handle(), plan: draft.plan, trial: draft.trial, text, files, picks,
            open: HashSet::new(), error: None });
        let focus = view.read(cx).focus.clone();
        open(view, 544., focus, window, cx);
    }

    fn crew_send(&mut self, session: &Entity<Session>, plan: Plan, text: String, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let direct = plan.mode == Mode::Direct;
        // A chat that so far only delegated still needs a record: the sidebar lists it and its cards reopen with it.
        let project = self.project_key(session.read(cx).project());
        if let Err(error) = session.update(cx, |session, _| session.register_delegation(&text, project)) {
            window.push_notification(error, cx);
            return;
        }
        self.crew_launch(session, plan, text, files, cx);
        if !direct { self.crew.runs.drafts.remove(&session.entity_id()); }
        else if let Some(draft) = self.crew.runs.drafts.get_mut(&session.entity_id()) { draft.trial = false; }
        session.update(cx, |session, cx| { session.draft_attachments.clear(); cx.notify(); });
        if let Some(index) = self.pane_of(session, cx) {
            self.panes[index].update(cx, |pane, cx| pane.crew_sent(window, cx));
        }
        self.session_started(session.clone(), cx);
    }
}

/// What the composer shows for a draft with a plan.
pub(crate) struct Chip {
    pub name: String,
    pub mode: Mode,
    pub role: Option<data::Role>,
}

pub(crate) fn crew_chip(workspace: &WeakEntity<Workspace>, session: &Entity<Session>, cx: &App) -> Option<Chip> {
    let workspace = workspace.upgrade()?;
    if session.read(cx).group.is_some() { return None; }
    let draft = workspace.read(cx).crew.runs.drafts.get(&session.entity_id())?;
    let role = (draft.plan.mode == Mode::Direct).then(|| draft.plan.seats().next().map(|seat| seat.role.clone())).flatten();
    Some(Chip { name: draft.plan.name.clone(), mode: draft.plan.mode, role })
}

/// `.ma-ref`: the plan on the draft, to change or remove.
pub(crate) fn crew_chip_element(chip: &Chip, session: &Entity<Session>) -> AnyElement {
    let pick = session.clone();
    let clear = session.entity_id();
    let label = format!("{} · {}", chip.name, chip.mode.label());
    h_flex().flex_none().max_w_full().mb(px(8.)).mr(px(4.)).self_start().rounded(px(7.)).border_1()
        .border_color(alpha(theme::ACCENT, 0.32)).bg(alpha(theme::ACCENT, 0.07)).text_color(color(theme::ACCENT_TEXT)).text_size(px(12.))
        .child(h_flex().id("crew-chip-pick").test_support().min_w_0().gap(px(6.)).px(px(7.)).py(px(5.)).rounded(px(6.))
            .tab_index(0).role(Role::Button).aria_label("更换委派").cursor_pointer()
            .hover(|style| style.bg(alpha(theme::ACCENT, 0.10))).focus_visible(|style| style.bg(alpha(theme::ACCENT, 0.10)))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("更换委派").build(window, cx))
            .child(Icon::new(flow_icon(chip.mode)).size(px(14.)).flex_none())
            .child(div().min_w_0().truncate().child(label))
            .on_click(move |_, window, cx| {
                let session = pick.clone();
                Workspace::with_global(window, cx, move |this, window, cx| this.crew_picker(session, window, cx));
            }))
        .child(div().id("crew-chip-clear").test_support().flex_none().size(px(24.)).flex().items_center().justify_center().rounded(px(6.))
            .tab_index(0).role(Role::Button).aria_label("移除委派").cursor_pointer()
            .hover(|style| style.bg(alpha(theme::ACCENT, 0.10))).focus_visible(|style| style.bg(alpha(theme::ACCENT, 0.10)))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("移除委派").build(window, cx))
            .child(Icon::new(Lucide::X).size(px(14.)))
            .on_click(move |_, window, cx| Workspace::with_global(window, cx, move |this, window, cx| this.crew_clear(clear, window, cx))))
        .into_any_element()
}

/// The composer's engine, mode and model while a 直接对话 holds them to the role.
pub(crate) fn crew_locks(role: &data::Role, narrow: bool, cx: &App) -> (AnyElement, AnyElement, AnyElement) {
    let locked = |id: &'static str, tip: String| h_flex().id(id).test_support().h(px(28.)).flex_none().gap(px(6.)).px(px(8.)).rounded(px(8.))
        .text_size(px(13.)).text_color(color(theme::TEXT_2)).opacity(0.43).role(Role::Button)
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx));
    let agent = AgentKind::from_id(&role.engine);
    let engine = locked("crew-lock-agent", "引擎随角色锁定。移除角色后可切换。".into())
        .children(agent.map(|agent| agents::mark(agent.setup(), 16.)))
        .when(!narrow, |button| button.child(engine_name(&role.engine)))
        .child(Icon::new(Lucide::Lock).size(px(12.)));
    let mode = locked("crew-lock-mode", "仅接收本次确认的材料".into())
        .child(Icon::new(Lucide::Lock).size(px(14.))).child("指定输入");
    let model_name = super::editor::model_label(role, cx);
    let model = locked("crew-lock-model", format!("跟随角色版本 · {model_name}"))
        .min_w_0().child(div().min_w_0().truncate().child(model_name)).child(Icon::new(Lucide::Lock).size(px(12.)));
    (engine.into_any_element(), mode.into_any_element(), model.into_any_element())
}

/// How a 交给智能体 row in the `@` menu is marked.
#[derive(Clone)]
pub(crate) enum CrewMark { Role(data::Glyph, data::Hue), File(String, String, Option<String>), Engine(AgentKind) }

/// One 交给智能体 row in the `@` menu: picking it puts `role` on the draft.
#[derive(Clone)]
pub(crate) struct CrewHit {
    pub role: data::Role,
    pub name: String,
    pub sub: String,
    pub mark: CrewMark,
}

/// The `.ca-mark.sm` before a 交给智能体 row.
pub(crate) fn crew_mark(mark: &CrewMark) -> AnyElement {
    match mark {
        CrewMark::Role(icon, tint) => h_flex().size(px(20.)).flex_none().justify_center().rounded(px(6.)).bg(alpha(hue(*tint), 0.14))
            .child(Icon::new(glyph(*icon)).size(px(12.)).text_color(color(hue(*tint)))).into_any_element(),
        CrewMark::File(name, desc, tint) => crate::extensions::settings::claude_ui::mark(name, desc, tint.as_deref(), true).into_any_element(),
        CrewMark::Engine(agent) => crate::agents::mark(agent.setup(), 16.).into_any_element(),
    }
}

/// A 临时找 role follows the parent without creating a library entry.
pub(super) fn temp_role(agent: AgentKind) -> data::Role {
    let task = "按本次任务要求执行。".to_owned();
    data::Role { id: data::new_id(), name: format!("临时 · {}", agent.setup().name), desc: task.clone(), task, hue: data::Hue::Slate,
        engine: agent.descriptor().id.to_owned(), temp: true, ..data::Role::following() }
}

impl Workspace {
    /// 交给智能体 rows for `@query` in `session`: saved agents, project agents, then 临时找 another engine.
    pub(crate) fn crew_mention_hits(&self, session: &Entity<Session>, query: &str, cx: &App) -> Vec<CrewHit> {
        let state = session.read(cx);
        if state.group.is_some() { return vec![]; }
        let project = state.project().to_path_buf();
        let query = query.to_lowercase();
        let hit = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let mine: Vec<CrewHit> = self.crew.library.as_ref().map(|library| library.roles().into_iter()
            .filter(|role| offered(role, &project) && (hit(&role.name) || hit(&role.desc)))
            .map(|role| CrewHit { role: role.clone(), name: role.name.clone(), sub: role.desc.clone(), mark: CrewMark::Role(role.glyph, role.hue) })
            .collect()).unwrap_or_default();
        let files: Vec<CrewHit> = data::project::load(&project).into_iter().filter(|agent| hit(&agent.name) || hit(&agent.desc))
            .map(|agent| CrewHit { role: claude_role(&agent, cx), name: agent.name.clone(), sub: agent.file.clone(),
                mark: CrewMark::File(agent.name.clone(), agent.desc.clone(), agent.color.clone()) })
            .collect();
        let mut hits: Vec<CrewHit> = if query.is_empty() {
            mine.first().into_iter().chain(mine.last().filter(|_| mine.len() > 1)).chain(files.first()).cloned().collect()
        } else {
            mine.into_iter().chain(files).take(4).collect()
        };
        let host = cx.global::<AgentHost>();
        hits.extend(AgentKind::all().into_iter()
            .filter(|agent| !agent.is_plugin() && host.usable(*agent))
            .filter(|agent| if query.is_empty() { *agent != state.agent } else { hit(agent.descriptor().id) || hit(agent.setup().name) })
            .map(|agent| CrewHit { role: temp_role(agent), name: format!("临时找 {}", agent.setup().name), sub: "用这条消息当任务，换个模型看看".into(),
                mark: CrewMark::Engine(agent) }));
        hits
    }

    /// Picking a 交给智能体 row: the role goes on the draft as a one-member delegation.
    pub(crate) fn crew_mention_pick(&mut self, session: &Entity<Session>, role: data::Role, window: &mut Window, cx: &mut Context<Self>) {
        self.crew_attach(session, Draft { plan: Plan::roles(vec![role], false), trial: false }, window, cx);
    }
}
