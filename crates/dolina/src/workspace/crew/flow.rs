//! The 固定流程 canvas: `.ma-bar`, `.ma-board` and `.ma-inspect`.

use super::*;
use super::editor::{area_input, check, details, duo, field, frame, line_input, open, tick};
use crate::crew::{STAGE_MAX, Seat, Stage};
use gpui_kit::component::input::TextareaState;
use gpui_kit::{PathBuilder, canvas, fill};

/// `--edge`: muted mixed 63% into line.
const EDGE: theme::Tone = theme::Tone::new(0x6a6a71, 0x95959d);
const REPEATS: [&str; 3] = ["不重复", "最多 2 轮", "最多 3 轮"];
const CONDITIONS: [&str; 2] = ["上一步全部成功", "上一步报告风险"];
const PARTIAL: [&str; 2] = ["允许部分结果", "所有任务成功后"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Node { Input, End, Seat(usize, usize), Stage(usize), Gate(usize) }

impl Node {
    fn key(self) -> String {
        match self {
            Self::Input => "input".into(),
            Self::End => "end".into(),
            Self::Seat(stage, seat) => format!("{stage}-{seat}"),
            Self::Stage(stage) => format!("stage-{stage}"),
            Self::Gate(stage) => format!("gate-{stage}"),
        }
    }
}

pub(in crate::workspace) struct Flow {
    pub(super) team: Team,
    pub(super) changed: bool,
    pub(super) node: Option<Node>,
    zoom: u16,
    scroll: ScrollHandle,
    inspect: ScrollHandle,
    focus: FocusHandle,
    /// The 本次任务 field, bound to one seat.
    task: Option<(usize, usize, Entity<TextareaState>, Subscription)>,
    slots: [Slot; 4],
    span: u8,
}

/// Width classes the prototype switches layout at.
fn span(width: f32) -> u8 { if width <= 690. { 1 } else if width <= 940. { 2 } else if width <= 1080. { 3 } else { 4 } }

fn stage_title(stage: &Stage) -> &'static str { if stage.seats.len() > 1 { "并行审查" } else { "独立执行" } }

/// Why a flow can't be saved yet.
fn invalid(library: &Library, team: &Team) -> Option<&'static str> {
    if team.steps.iter().any(|stage| stage.seats.iter().any(|seat| seat.task.trim().is_empty())) {
        return Some("请给每位成员填写任务。");
    }
    if team.name.trim().is_empty() { return Some("请填写团队名称。"); }
    if library.teams().iter().any(|other| other.id != team.id && other.name == team.name.trim()) {
        return Some("团队名称重复，请先改名。");
    }
    None
}

impl Workspace {
    /// Opens the flow canvas for `team`. `changed` marks a draft that still needs saving.
    pub(super) fn crew_flow(&mut self, team: Team, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let width = f32::from(window.viewport_size().width) - RAIL_WIDTH;
        let node = (span(width) > 2).then(|| Node::Seat(0, team.steps.first().map_or(0, |stage| stage.seats.len().min(2).saturating_sub(1))));
        self.crew.tab = 1;
        self.crew.flow = Some(Flow { team, changed, node: None, zoom: 100, scroll: ScrollHandle::new(), inspect: ScrollHandle::new(),
            focus: cx.focus_handle(), task: None, slots: std::array::from_fn(|_| Slot::new(cx)), span: span(width) });
        if self.crew.opened.is_none() { self.show_crew(1, window, cx); }
        self.flow_select(node, window, cx);
        window.focus(&self.crew.focus, cx);
        cx.notify();
    }

    /// Runs `then` now, or after the user saves or drops unsaved flow changes.
    pub(in crate::workspace) fn crew_guard(&mut self, then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = self.crew.flow.as_ref().filter(|flow| flow.changed && self.crew.opened.is_some()) else {
            then(self, window, cx);
            return;
        };
        let name = if flow.team.name.trim().is_empty() { "未命名团队".to_owned() } else { flow.team.name.clone() };
        let owner = cx.entity().downgrade();
        let then: Rc<std::cell::RefCell<Option<Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>>>> =
            Rc::new(std::cell::RefCell::new(Some(Box::new(then))));
        let (drop_owner, drop_then) = (owner.clone(), then.clone());
        let text: SharedString = format!("「{name}」还有未保存的配置，离开后会丢失。").into();
        ask("保留流程改动？".into(), move || small(text.clone()).text_size(px(12.5)), vec![
            ("继续编辑", Kind::Ghost, Rc::new(|window: &mut Window, cx: &mut App| window.close_dialog(cx))),
            ("放弃改动", Kind::Risky, Rc::new(move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let next = drop_then.borrow_mut().take();
                drop_owner.update(cx, |this, cx| {
                    if let Some(flow) = &mut this.crew.flow { flow.changed = false; }
                    if let Some(next) = next { next(this, window, cx); }
                }).ok();
            })),
            ("保存并离开", Kind::Primary, Rc::new(move |window: &mut Window, cx: &mut App| {
                let next = then.borrow_mut().take();
                owner.update(cx, |this, cx| {
                    if this.flow_save(window, cx) {
                        window.close_dialog(cx);
                        if let Some(next) = next { next(this, window, cx); }
                    } else if let Some(next) = next {
                        *then.borrow_mut() = Some(next);
                    }
                }).ok();
            })),
        ], window, cx);
    }

    pub(super) fn flow_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.crew_guard(|this, window, cx| {
            this.crew.flow = None;
            this.crew_tab(1, window, cx);
            window.focus(&this.crew.focus, cx);
        }, window, cx);
    }

    fn flow_dirty(&mut self, cx: &mut Context<Self>) {
        if let Some(flow) = &mut self.crew.flow { flow.changed = true; }
        cx.notify();
    }

    pub(super) fn flow_select(&mut self, node: Option<Node>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = &mut self.crew.flow else { return };
        flow.node = node;
        flow.inspect.set_offset(point(px(0.), px(0.)));
        flow.task = None;
        if let Some(Node::Seat(stage, seat)) = node && let Some(current) = flow.team.steps.get(stage).and_then(|stage| stage.seats.get(seat)) {
            let text = current.task.clone();
            let input = cx.new(|cx| TextareaState::new(window, cx));
            input.update(cx, |input, cx| input.set_value(text, window, cx));
            let subscription = cx.subscribe(&input, move |this: &mut Workspace, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    if let Some(flow) = &mut this.crew.flow && let Some(seat) = flow.team.steps.get_mut(stage).and_then(|item| item.seats.get_mut(seat))
                        && seat.task != value {
                        seat.task = value;
                        flow.changed = true;
                    }
                    cx.notify();
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            });
            flow.task = Some((stage, seat, input, subscription));
        }
        if node.is_some() && span(f32::from(window.viewport_size().width) - RAIL_WIDTH) <= 2 {
            let focus = flow.focus.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Publishes the flow. Returns false, with a notice, when it can't be saved.
    pub(super) fn flow_save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (Some(flow), Some(library)) = (&self.crew.flow, &self.crew.library) else { return false };
        if let Some(error) = invalid(library, &flow.team) {
            window.push_notification(error, cx);
            return false;
        }
        if !flow.changed { return true; }
        let mut next = library.clone();
        match next.publish_team(flow.team.clone(), agent_core::now_ms()) {
            Ok(saved) => {
                if !self.crew_commit(next, window, cx) { return false; }
                if let Some(flow) = &mut self.crew.flow {
                    flow.team = saved.clone();
                    flow.changed = false;
                }
                window.push_notification(format!("已保存 {}", saved.revision_name()), cx);
                true
            }
            Err(error) => {
                window.push_notification(error.to_string(), cx);
                false
            }
        }
    }

    /// 试运行 and 放入对话 use the saved revision.
    fn flow_use(&mut self, trial: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(flow), Some(library)) = (&self.crew.flow, &self.crew.library) else { return };
        if let Some(error) = invalid(library, &flow.team) {
            window.push_notification(error, cx);
            return;
        }
        if flow.changed {
            let owner = cx.entity().downgrade();
            let next = flow.team.version + 1;
            let text: SharedString = format!("保存为 v{next}，已有运行继续使用原版本。").into();
            ask("保存改动后继续？".into(), move || note(text.clone(), false, Lucide::Shield), vec![
                ("取消", Kind::Ghost, Rc::new(|window: &mut Window, cx: &mut App| window.close_dialog(cx))),
                ("保存并继续", Kind::Primary, Rc::new(move |window: &mut Window, cx: &mut App| {
                    owner.update(cx, |this, cx| {
                        if this.flow_save(window, cx) {
                            window.close_dialog(cx);
                            this.flow_use(trial, window, cx);
                        }
                    }).ok();
                })),
            ], window, cx);
            return;
        }
        let id = flow.team.id.clone();
        self.crew_use_team(&id, trial, window, cx);
    }

    pub(super) fn flow_key(&mut self, event: &gpui_kit::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(flow) = &self.crew.flow else { return false };
        let keys = &event.keystroke;
        if keys.key == "escape" {
            if flow.node.is_some() { self.flow_select(None, window, cx); } else { self.flow_close(window, cx); }
            return true;
        }
        if keys.key == "s" && (keys.modifiers.platform || keys.modifiers.control) {
            self.flow_save(window, cx);
            return true;
        }
        false
    }

    pub(super) fn render_flow(&mut self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let class = span(width);
        let Some(flow) = &mut self.crew.flow else { return div().into_any_element() };
        if flow.span > 2 && class <= 2 && flow.node.is_some() {
            flow.node = None;
            flow.task = None;
        }
        flow.span = class;
        let flow = self.crew.flow.as_ref().expect("flow");
        let Some(library) = &self.crew.library else { return div().into_any_element() };
        let tiny = class == 1;
        let narrow = class <= 2;
        let bar = self.flow_bar(flow, class, cx);
        let z = f32::from(flow.zoom) / 100.;
        let (node_width, gap) = match class { 1 => (208., 12.), 2 | 3 => (181., 16.), _ => (210., 30.) };
        let map = self.flow_map(flow, library, node_width, gap, tiny, z, cx);
        let dots = canvas(|_, _, _| {}, |bounds, _, window, _| {
            let dot = alpha(theme::MUTED, 0.29);
            let step = 18.;
            let mut y = f32::from(bounds.origin.y) + step / 2.;
            while y < f32::from(bounds.origin.y + bounds.size.height) {
                let mut x = f32::from(bounds.origin.x) + step / 2.;
                while x < f32::from(bounds.origin.x + bounds.size.width) {
                    window.paint_quad(fill(gpui_kit::Bounds::new(point(px(x - 0.85), px(y - 0.85)), gpui_kit::size(px(1.7), px(1.7))), dot)
                        .corner_radii(px(0.85)));
                    x += step;
                }
                y += step;
            }
        }).absolute().inset_0().size_full();
        let float = self.flow_float(flow, tiny, cx);
        let blocked = narrow && flow.node.is_some();
        let board = div().id("crew-flow-board").test_support().relative().flex_1().min_w_0().h_full().bg(color(PAPER)).overflow_hidden()
            .child(dots)
            .child(div().id("crew-flow-scroll").absolute().top_0().left_0().right_0().bottom(px(if tiny { 46. } else { 0. }))
                .overflow_scroll().track_scroll(&flow.scroll)
                .child(div().min_w_full().min_h_full().flex().justify_center().items_center()
                    .pt(px(if tiny { 28. } else { 44. })).px(px(if tiny { 8. } else { 22. })).pb(px(if tiny { 26. } else { 84. }))
                    .child(map)))
            .child(float)
            .when(blocked, |board| board.child(div().id("crew-flow-inert").absolute().inset_0().occlude()));
        let inspector = flow.node.map(|node| self.flow_inspector(flow, library, node, class, window, cx));
        v_flex().flex_1().min_h_0()
            .child(bar)
            .child(h_flex().id("crew-flow-editor").flex_1().min_h_0().relative().items_stretch().child(board).children(inspector))
            .into_any_element()
    }

    fn flow_bar(&self, flow: &Flow, class: u8, cx: &mut Context<Self>) -> AnyElement {
        let tiny = class == 1;
        let title = if flow.team.name.trim().is_empty() { "未命名团队".to_owned() } else { flow.team.name.clone() };
        let lead = h_flex().gap(px(9.)).flex_1().min_w_0().when(tiny, |lead| lead.w_full().flex_none())
            .child(icon_button("crew-flow-list", Lucide::ChevronLeft, 28.).test_support().tab_index(0).role(Role::Button).aria_label("团队列表")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("团队列表").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.flow_close(window, cx))))
            .child(div().id("crew-flow-title").test_support().min_w_0().truncate().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD)
                .tab_index(0).role(Role::Button).aria_label(format!("修改名称 {title}")).cursor_pointer()
                .hover(|style| style.text_color(color(theme::ACCENT_TEXT)).underline())
                .child(title)
                .on_click(cx.listener(|this, _, window, cx| this.flow_config(window, cx))))
            .when(flow.team.version > 0, |lead| lead.child(version(flow.team.version)))
            .child(div().flex_none().px(px(8.)).py(px(3.)).rounded(px(7.)).bg(color(theme::SIDE)).text_size(px(12.)).text_color(color(theme::TEXT_2))
                .child("固定流程"))
            .child(icon_button("crew-flow-rename", Lucide::Pencil, 28.).test_support().tab_index(0).role(Role::Button).aria_label("修改名称和运行限制")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("修改名称和运行限制").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.flow_config(window, cx))))
            .when(class > 2, |lead| lead.child(small(if flow.changed { "有未保存的改动" } else { "已保存" }).flex_none()));
        let compact = |button: gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>| if tiny { button.h(px(28.)).px(px(9.)).text_size(px(12.5)) } else { button };
        h_flex().id("crew-flow-bar").test_support().flex_none().min_h(px(70.)).border_b_1().border_color(color(theme::LINE))
            .gap(px(if tiny { 6. } else { 9. })).when(class <= 2, |bar| bar.flex_wrap())
            .px(px(match class { 1 => 12., 2 | 3 => 16., _ => 28. })).py(px(match class { 1 => 9., 2 | 3 => 10., _ => 12. }))
            .child(lead)
            .child(compact(action("crew-flow-add", "添加步骤", Some(Lucide::Plus), Kind::Ghost, false))
                .on_click(cx.listener(|this, _, window, cx| this.flow_add(None, window, cx))))
            .child(compact(action("crew-flow-save", "保存", None, Kind::Plain, false)).when(!flow.changed, |button| button.opacity(0.43).cursor_default())
                .on_click(cx.listener(|this, _, window, cx| { this.flow_save(window, cx); })))
            .child(compact(action("crew-flow-preview", "试运行", Some(Lucide::Play), Kind::Primary, false))
                .on_click(cx.listener(|this, _, window, cx| this.flow_use(true, window, cx))))
            .child(icon_button("crew-flow-use", Lucide::MessageSquare, 28.).test_support().tab_index(0).role(Role::Button).aria_label("放入对话")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("放入对话").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.flow_use(false, window, cx))))
            .into_any_element()
    }

    fn flow_float(&self, flow: &Flow, tiny: bool, cx: &mut Context<Self>) -> AnyElement {
        let zoom = flow.zoom;
        let step = |this: &mut Workspace, change: i16, cx: &mut Context<Workspace>| {
            if let Some(flow) = &mut this.crew.flow {
                flow.zoom = if change == 0 { 100 } else { (flow.zoom as i16 + change).clamp(50, 150) as u16 };
            }
            cx.notify();
        };
        h_flex().id("crew-flow-zoom").test_support().absolute().gap(px(3.)).p(px(4.)).bg(color(theme::MAIN)).border_color(color(theme::LINE))
            .when(!tiny, |bar| bar.bottom(px(18.)).left(px(20.)).rounded(px(11.)).border_1()
                .shadow(vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.035), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false }]))
            .when(tiny, |bar| bar.bottom_0().left_0().right_0().h(px(46.)).justify_center().border_t_1())
            .child(icon_button("crew-flow-less", Lucide::Minus, 28.).tab_index(0).role(Role::Button).aria_label("缩小")
                .on_click(cx.listener(move |this, _, _, cx| step(this, -10, cx))))
            .child(div().id("crew-flow-reset").min_w(px(44.)).h(px(28.)).flex().items_center().justify_center().rounded(px(7.))
                .text_size(px(12.)).text_color(color(theme::MUTED)).cursor_pointer().tab_index(0).role(Role::Button).aria_label("恢复原始大小")
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                .child(format!("{zoom}%")).on_click(cx.listener(move |this, _, _, cx| step(this, 0, cx))))
            .child(icon_button("crew-flow-more", Lucide::Plus, 28.).tab_index(0).role(Role::Button).aria_label("放大")
                .on_click(cx.listener(move |this, _, _, cx| step(this, 10, cx))))
            .child(div().w(px(1.)).h(px(18.)).mx(px(4.)).bg(color(theme::LINE)))
            .child(icon_button("crew-flow-config", Lucide::SlidersVertical, 28.).tab_index(0).role(Role::Button).aria_label("运行限制")
                .on_click(cx.listener(|this, _, window, cx| this.flow_config(window, cx))))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn flow_map(&self, flow: &Flow, library: &Library, node_width: f32, gap: f32, tiny: bool, z: f32, cx: &mut Context<Self>) -> AnyElement {
        let s = move |value: f32| px(value * z);
        let selected = flow.node;
        let materials = |seat: &Seat| if seat.files { "任务说明 · 附件和引用的文件" } else { "任务说明" };
        let node = |key: Node, short: bool, edge: (bool, bool), body: gpui_kit::Div, cx: &mut Context<Self>| -> AnyElement {
            let on = selected == Some(key);
            let width = if short { if tiny { 210. } else { 244. } } else { node_width };
            let port = |top: bool| div().absolute().left(relative(0.5)).ml(s(-3.5)).size(s(7.)).rounded_full().border(s(1.5))
                .border_color(color(if on { theme::ACCENT } else { EDGE })).bg(color(if on { theme::ACCENT } else { theme::MAIN }))
                .when(top, |port| port.top(s(-5.))).when(!top, |port| port.bottom(s(-5.)));
            v_flex().id(SharedString::from(format!("crew-node-{}", key.key()))).test_support().relative().flex_none().w(s(width))
                .p(if short { s(12.) } else { s(14.) }).when(short, |node| node.px(s(15.))).gap(s(10.)).rounded(s(13.))
                .border_1().border_color(color(if on { theme::ACCENT } else { theme::LINE })).bg(color(theme::MAIN))
                .shadow(if on {
                    vec![BoxShadow { color: alpha(theme::ACCENT, 0.17), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: s(3.), inset: false },
                        BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.06), offset: point(px(0.), s(3.)), blur_radius: s(8.), spread_radius: px(0.), inset: false }]
                } else {
                    vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.03), offset: point(px(0.), s(2.)), blur_radius: s(5.), spread_radius: px(0.), inset: false }]
                })
                .when(!on, |node| node.hover(|style| style.border_color(color(theme::MUTED))))
                .cursor_pointer().tab_index(0).role(Role::Button).aria_selected(on)
                .when(edge.0, |node| node.child(port(true))).when(edge.1, |node| node.child(port(false)))
                .child(body)
                .on_click(cx.listener(move |this, _, window, cx| this.flow_select(Some(key), window, cx)))
                .into_any_element()
        };
        let line = |title: String, sub: String, icon: Lucide, tone: theme::Tone| {
            h_flex().w_full().gap(s(9.)).child(scaled_pic(icon, tone, false, z))
                .child(v_flex().flex_1().min_w_0()
                    .child(div().truncate().text_size(s(14.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().truncate().text_size(s(12.)).line_height(relative(1.55)).text_color(color(theme::MUTED)).child(sub)))
                .child(Icon::new(Lucide::ChevronRight).size(s(12.)).flex_none().text_color(color(theme::MUTED)))
        };
        let chain = |label: Option<String>| div().relative().w_full().h(s(48.)).flex().items_center().justify_center()
            .child(div().absolute().top(s(4.)).bottom(s(4.)).left(relative(0.5)).ml(s(-0.75)).w(s(1.5)).bg(color(EDGE)))
            .children(label.map(|label| div().relative().px(s(9.)).py(s(2.)).rounded(s(7.)).bg(color(theme::RAISED)).border_1()
                .border_color(color(theme::LINE)).text_size(s(12.)).text_color(color(theme::MUTED)).child(label)));
        let files = flow.team.steps.iter().flat_map(|stage| &stage.seats).filter(|seat| seat.files).count();
        let mut map = v_flex().flex_none().items_center()
            .child(node(Node::Input, true, (false, true), line("任务输入".into(),
                if files > 0 { "任务说明和附件 · 逐项授权".into() } else { "任务说明 · 逐项授权".into() }, Lucide::FileText, theme::BLUE), cx));
        for (index, stage) in flow.team.steps.iter().enumerate() {
            if index > 0 {
                let title = if stage.condition { "发现风险后继续" } else { "上一步完成后继续" };
                let sub = if stage.approval { "等待我的确认" } else if stage.share { "传递上一步结论" } else { "不传递上一步结果" };
                map = map.child(chain(None)).child(node(Node::Gate(index), true, (true, true),
                    line(title.into(), sub.into(), if stage.approval { Lucide::Shield } else { Lucide::GitBranch }, theme::ORANGE), cx));
            }
            let count = stage.seats.len();
            let members: Vec<AnyElement> = stage.seats.iter().enumerate().map(|(seat_index, seat)| {
                let role = library.role(&seat.pin);
                let (name, engine, glyph_icon, tone) = role.map_or_else(
                    || ("成员已删除".to_owned(), String::new(), Lucide::Bot, theme::SLATE),
                    |role| (role.name.clone(), role.engine.clone(), glyph(role.glyph), hue(role.hue)));
                let body = v_flex().gap(s(10.)).w_full()
                    .child(h_flex().w_full().gap(s(9.)).child(scaled_pic(glyph_icon, tone, true, z))
                        .child(div().min_w_0().truncate().text_size(s(14.)).font_weight(FontWeight::SEMIBOLD).child(name)))
                    .child(div().w_full().truncate().text_size(s(12.)).line_height(relative(1.55)).text_color(color(theme::MUTED)).child(materials(seat)))
                    .child(h_flex().w_full().gap(s(6.)).pt(s(9.)).border_t_1().border_color(color(theme::LINE_SOFT)).text_size(s(12.)).text_color(color(theme::MUTED))
                        .children(AgentKind::from_id(&engine).map(|agent| agents::mark(agent.setup(), 14. * z)))
                        .child(div().min_w_0().truncate().child(engine_name(&engine)))
                        .child(div().flex_1())
                        .child(version(seat.pin.version)));
                node(Node::Seat(index, seat_index), false, (!tiny || count == 1, !tiny || count == 1), body, cx)
            }).collect();
            let row = if tiny {
                v_flex().gap(s(12.)).px(s(22.)).when(count > 1, |row| row.py(s(9.)).border_1().border_color(color(EDGE)).rounded(s(14.)))
                    .children(members).into_any_element()
            } else {
                h_flex().items_stretch().gap(s(gap)).children(members).into_any_element()
            };
            let width = count as f32 * node_width + (count as f32 - 1.) * gap;
            map = map.child(chain(None).h(s(if count > 1 && !tiny { 0. } else { 48. })).when(count > 1 && !tiny, |chain| chain.invisible()))
                .when(count > 1 && !tiny, |map| map.child(wire(count, width, node_width, false, z)))
                .when(count > 1 && tiny, |map| map.child(chain(Some(format!("并行 · {count} 项")))))
                .child(row)
                .when(count > 1 && !tiny, |map| map.child(wire(count, width, node_width, true, z)))
                .when(count == 1 || tiny, |map| map.child(chain(None)));
            let sub = format!("{count} 项任务 · {}最多 {} 轮", if stage.approval { "人工确认 · " } else { "" }, stage.repeat);
            map = map.child(node(Node::Stage(index), true, (true, true),
                line(if count > 1 { "汇合审查结果".into() } else { "收取结果".into() }, sub, Lucide::GitFork, VIOLET), cx));
        }
        map.child(div().relative().w_full().h(s(48.)).flex().items_center().justify_center()
                .child(div().absolute().top(s(4.)).bottom(s(4.)).left(relative(0.5)).ml(s(-0.75)).w(s(1.5)).bg(color(EDGE)))
                .child(h_flex().id("crew-flow-plus").test_support().relative().size(s(22.)).justify_center().rounded(s(7.)).border_1()
                    .border_color(color(theme::LINE)).bg(color(theme::MAIN)).text_color(color(theme::MUTED)).cursor_pointer()
                    .tab_index(0).role(Role::Button).aria_label("添加下一步")
                    .hover(|style| style.text_color(color(theme::ACCENT_TEXT)).border_color(color(theme::ACCENT)))
                    .child(Icon::new(Lucide::Plus).size(s(14.)))
                    .on_click(cx.listener(|this, _, window, cx| this.flow_add(None, window, cx)))))
            .child(node(Node::End, true, (true, false), line("回传主对话".into(),
                if flow.team.partial { "允许部分结果 · 标注缺口".into() } else { "所有任务成功后交付".into() }, Lucide::MessageSquareText, TEAL), cx))
            .into_any_element()
    }

    fn flow_inspector(&self, flow: &Flow, library: &Library, node: Node, class: u8, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let title = match node { Node::Input => "输入材料", Node::End => "交付规则", Node::Stage(_) | Node::Gate(_) => "阶段设置", Node::Seat(..) => "任务设置" };
        let owner = cx.entity().downgrade();
        let edit = move |change: Box<dyn Fn(&mut Flow)>, cx: &mut App| {
            owner.update(cx, |this, cx| {
                if let Some(flow) = &mut this.crew.flow { change(flow); flow.changed = true; }
                cx.notify();
            }).ok();
        };
        let body = match node {
            Node::Input => v_flex().gap(px(15.))
                .child(small("委派和试运行都发送你在输入框里写的任务说明。放入对话后，发送前再逐人确认材料。"))
                .child(v_flex().gap(px(6.)).child(div().font_weight(FontWeight::SEMIBOLD).child("任务说明"))
                    .child(note("发给每位成员。", false, Lucide::FileText)))
                .child(v_flex().gap(px(6.)).child(div().font_weight(FontWeight::SEMIBOLD).child("附件和引用的文件"))
                    .child(note("只发给在任务设置里勾选了这一项的成员。发送前仍可逐人取消。", false, Lucide::Shield))),
            Node::End => {
                let set = edit.clone();
                v_flex().gap(px(15.))
                    .child(field("汇总时机", select("crew-flow-partial", PARTIAL.iter().map(|label| (*label).into()).collect(),
                        usize::from(!flow.team.partial), false, &flow.slots[0],
                        move |index, _, cx| set(Box::new(move |flow| flow.team.partial = index == 0), cx))))
                    .child(note("交回发起本次任务的主对话。按任务标注来源，缺失的结果保留原因。", false, Lucide::MessageSquare))
            }
            Node::Stage(index) | Node::Gate(index) => self.stage_inspector(flow, library, index, edit, cx),
            Node::Seat(stage, seat) => self.seat_inspector(flow, library, stage, seat, edit, window, cx),
        };
        let overlay = class <= 2;
        let width = match class {
            4 => (f32::from(window.viewport_size().width) * 0.24).clamp(305., 375.),
            3 => 285.,
            _ => 350f32.min(f32::from(window.viewport_size().width) - RAIL_WIDTH),
        };
        let pad = if class == 3 { 17. } else { 21. };
        v_flex().id("crew-flow-inspect").test_support().track_focus(&flow.focus).flex_none().w(px(width)).h_full().min_h_0()
            .border_l_1().border_color(color(theme::LINE)).bg(color(theme::MAIN))
            .when(overlay, |panel| panel.absolute().right_0().top_0().bottom_0()
                .shadow(vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.07), offset: point(px(-8.), px(0.)), blur_radius: px(30.), spread_radius: px(0.), inset: false }]))
            .child(div().id("crew-flow-inspect-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&flow.inspect)
                .child(v_flex().gap(px(15.)).pt(px(pad)).px(px(pad)).pb(px(32.))
                    .child(h_flex().gap(px(9.)).child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(icon_button("crew-flow-unselect", Lucide::X, 28.).tab_index(0).role(Role::Button).aria_label("关闭设置")
                            .on_click(cx.listener(|this, _, window, cx| this.flow_select(None, window, cx)))))
                    .child(body)))
            .into_any_element()
    }

    fn stage_inspector(&self, flow: &Flow, library: &Library, index: usize, edit: impl Fn(Box<dyn Fn(&mut Flow)>, &mut App) + Clone + 'static,
        cx: &mut Context<Self>) -> gpui_kit::Div {
        let Some(stage) = flow.team.steps.get(index) else { return v_flex() };
        let rows = stage.seats.iter().enumerate().map(|(seat_index, seat)| {
            let role = library.role(&seat.pin);
            ends(h_flex(), seat_index == 0, seat_index + 1 == stage.seats.len()).id(("crew-stage-member", seat_index)).w_full().gap(px(12.)).p(px(11.)).cursor_pointer().tab_index(0).role(Role::Button)
                .when(seat_index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                .hover(|style| style.bg(color(theme::HOVER)))
                .child(role.map_or_else(|| pic(Lucide::Bot, theme::SLATE, true), |role| pic(glyph(role.glyph), hue(role.hue), true)))
                .child(details(role.map_or("成员已删除".to_owned(), |role| role.name.clone()), role.map_or(String::new(), |role| editor::model_label(role, cx))))
                .child(Icon::new(Lucide::ChevronRight).size(px(14.)).text_color(color(theme::MUTED)))
                .on_click(cx.listener(move |this, _, window, cx| this.flow_select(Some(Node::Seat(index, seat_index)), window, cx)))
        }).collect::<Vec<_>>();
        let set = edit.clone();
        let condition = select("crew-flow-condition", CONDITIONS.iter().map(|label| (*label).into()).collect(), usize::from(stage.condition), false,
            &flow.slots[1], move |choice, _, cx| set(Box::new(move |flow| flow.team.steps[index].condition = choice == 1), cx));
        let set = edit.clone();
        let repeat = select("crew-flow-repeat", REPEATS.iter().map(|label| (*label).into()).collect(), usize::from(stage.repeat.clamp(1, 3) - 1), false,
            &flow.slots[2], move |choice, _, cx| set(Box::new(move |flow| flow.team.steps[index].repeat = choice as u8 + 1), cx));
        let (share, approval) = (stage.share, stage.approval);
        let toggle_share = edit.clone();
        let toggle_approval = edit;
        v_flex().gap(px(15.))
            .child(v_flex().child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(format!("第 {} 阶段 · {}", index + 1, stage_title(stage))))
                .child(small(format!("最多 {} 项同时执行", stage.seats.len().min(flow.team.limit as usize)))))
            .child(v_flex().flex_none().rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(PAPER)).overflow_hidden().children(rows))
            .when(stage.seats.len() < STAGE_MAX, |body| body.child(action("crew-flow-parallel", "添加并行成员", Some(Lucide::Plus), Kind::Ghost, false)
                .on_click(cx.listener(move |this, _, window, cx| this.flow_add(Some(index), window, cx)))))
            .when(index > 0, |body| body.child(field("执行条件", condition))
                .child(check("crew-flow-share", share, "允许读取上一步的结论",
                    move |_, cx| toggle_share(Box::new(move |flow| flow.team.steps[index].share = !share), cx))))
            .child(check("crew-flow-approval", approval, "执行前需要我确认",
                move |_, cx| toggle_approval(Box::new(move |flow| flow.team.steps[index].approval = !approval), cx)))
            .child(field("发现风险时重复检查", repeat))
            .child(small("没有发现风险就结束重复。达到上限仍有风险时保留结论，等待处理。"))
            .when(flow.team.steps.len() > 1, |body| body.child(action("crew-flow-remove-step", "移除阶段", Some(Lucide::Trash), Kind::Danger, false)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(flow) = &mut this.crew.flow && flow.team.steps.len() > 1 {
                        flow.team.steps.remove(index);
                        flow.team.steps[0].condition = false;
                        flow.team.steps[0].share = false;
                        flow.changed = true;
                    }
                    this.flow_select(None, window, cx);
                }))))
    }

    #[allow(clippy::too_many_arguments)]
    fn seat_inspector(&self, flow: &Flow, library: &Library, stage: usize, seat: usize, edit: impl Fn(Box<dyn Fn(&mut Flow)>, &mut App) + Clone + 'static,
        window: &mut Window, cx: &mut Context<Self>) -> gpui_kit::Div {
        let Some(current) = flow.team.steps.get(stage).and_then(|item| item.seats.get(seat)) else { return v_flex() };
        let role = library.role(&current.pin);
        let mut options: Vec<data::Role> = role.cloned().into_iter().collect();
        options.extend(library.roles().into_iter().filter(|other| Some(other.pin()) != role.map(|role| role.pin())).cloned());
        let labels = options.iter().map(|role| role.revision_name().into()).collect();
        let owner = cx.entity().downgrade();
        let choices = options.clone();
        let member = select("crew-flow-role", labels, 0, false, &flow.slots[3], move |index, window, cx| {
            let Some(next) = choices.get(index).cloned() else { return };
            owner.update(cx, |this, cx| {
                let Some(flow) = &mut this.crew.flow else { return };
                let taken = flow.team.steps[stage].seats.iter().enumerate().any(|(other, item)| other != seat && item.pin.id == next.id);
                if taken {
                    window.push_notification("同一阶段不能重复选择成员", cx);
                    return;
                }
                let item = &mut flow.team.steps[stage].seats[seat];
                item.pin = next.pin();
                flow.changed = true;
                this.flow_select(Some(Node::Seat(stage, seat)), window, cx);
            }).ok();
        });
        let files = current.files;
        let toggle = edit;
        let task = flow.task.as_ref().filter(|(at_stage, at_seat, ..)| *at_stage == stage && *at_seat == seat)
            .map(|(_, _, input, _)| area_input(input, "本次任务", "描述这位成员在本流程中的任务", 5., window, cx));
        let item = &flow.team.steps[stage];
        v_flex().gap(px(15.))
            .child(h_flex().gap(px(9.))
                .child(role.map_or_else(|| pic(Lucide::Bot, theme::SLATE, false), |role| pic(glyph(role.glyph), hue(role.hue), false)))
                .child(details(role.map_or("成员已删除".to_owned(), |role| role.name.clone()),
                    role.map_or(String::new(), |role| format!("{} · {}", engine_name(&role.engine), editor::model_label(role, cx)))))
                .child(version(current.pin.version)))
            .child(div().h(px(1.)).my(px(3.)).bg(color(theme::LINE_SOFT)))
            .child(field("执行成员", member))
            .children(task.map(|task| field("本次任务", task)))
            .child(v_flex().child(div().font_weight(FontWeight::SEMIBOLD).child("允许读取"))
                .child(v_flex().mt(px(6.))
                    .child(h_flex().gap(px(9.)).py(px(5.)).text_size(px(13.)).text_color(color(theme::TEXT_2)).opacity(0.43)
                        .child(tick(true)).child("任务说明 · 始终发送"))
                    .child(check("crew-flow-files", files, "附件和引用的文件",
                        move |_, cx| toggle(Box::new(move |flow| flow.team.steps[stage].seats[seat].files = !files), cx)))))
            .child(note("仅接收勾选的材料和本次任务。不能读取对话历史或修改项目。", false, Lucide::Shield))
            .child(div().h(px(1.)).my(px(3.)).bg(color(theme::LINE_SOFT)))
            .child(h_flex().id("crew-flow-stage-link").w_full().gap(px(12.)).p(px(11.)).rounded(px(14.)).border_1().border_color(color(theme::LINE))
                .bg(color(PAPER)).cursor_pointer().tab_index(0).role(Role::Button).hover(|style| style.bg(color(theme::HOVER)))
                .child(details(format!("阶段 {} · {}", stage + 1, stage_title(item)),
                    format!("{} 位成员 · {}", item.seats.len(), if item.approval { "需要审批" } else { "自动执行" })))
                .child(Icon::new(Lucide::ChevronRight).size(px(14.)).text_color(color(theme::MUTED)))
                .on_click(cx.listener(move |this, _, window, cx| this.flow_select(Some(Node::Stage(stage)), window, cx))))
            .when(item.seats.len() < STAGE_MAX, |body| body.child(action("crew-flow-seat-parallel", "添加并行成员", Some(Lucide::Plus), Kind::Ghost, false)
                .on_click(cx.listener(move |this, _, window, cx| this.flow_add(Some(stage), window, cx)))))
            .when(item.seats.len() > 1, |body| body.child(action("crew-flow-remove-member", "移除成员", Some(Lucide::Trash), Kind::Danger, false)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(flow) = &mut this.crew.flow && flow.team.steps[stage].seats.len() > 1 {
                        flow.team.steps[stage].seats.remove(seat);
                        flow.changed = true;
                    }
                    this.flow_select(Some(Node::Stage(stage)), window, cx);
                }))))
    }

    /// 添加下一步 (`stage` is `None`) or 添加并行成员 to `stage`.
    pub(super) fn flow_add(&mut self, stage: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(flow), Some(library)) = (&self.crew.flow, &self.crew.library) else { return };
        let taken: Vec<String> = stage.and_then(|index| flow.team.steps.get(index))
            .map(|item| item.seats.iter().map(|seat| seat.pin.id.clone()).collect()).unwrap_or_default();
        let roles: Vec<data::Role> = library.roles().into_iter().filter(|role| !taken.contains(&role.id)).cloned().collect();
        let existing = taken.len();
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| StagePicker { owner, focus: cx.focus_handle(), stage, roles, existing, picked: vec![],
            condition: false, approval: false, share: false, error: None });
        let focus = view.read(cx).focus.clone();
        open(view, 514., focus, window, cx);
    }

    pub(super) fn flow_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = &self.crew.flow else { return };
        let team = flow.team.clone();
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx).placeholder("例如，方案评审与复核").default_value(team.name.clone()));
            let subscription = cx.subscribe(&name, |_: &mut FlowConfig, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Focus | InputEvent::Blur | InputEvent::Change) { cx.notify(); }
            });
            FlowConfig { owner, focus: cx.focus_handle(), name, limit: team.limit.clamp(1, 3), timeout: team.timeout,
                slots: std::array::from_fn(|_| Slot::new(cx)), error: None, _subscription: subscription }
        });
        let focus = view.read(cx).name.read(cx).focus_handle(cx);
        open(view, 514., focus, window, cx);
    }
}

fn scaled_pic(icon: Lucide, tone: theme::Tone, mini: bool, z: f32) -> gpui_kit::Div {
    let (size, round, glyph) = if mini { (26., 8., 15.) } else { (36., 11., 19.) };
    h_flex().flex_none().size(px(size * z)).justify_center().rounded(px(round * z)).bg(alpha(tone, 0.12)).text_color(color(tone))
        .child(Icon::new(icon).size(px(glyph * z)))
}

/// The forked connector above (or, `reverse`, below) a parallel stage.
fn wire(count: usize, width: f32, node_width: f32, reverse: bool, z: f32) -> impl IntoElement {
    let height = 62.;
    canvas(|_, _, _| {}, move |bounds, _, window, _| {
        let origin = bounds.origin;
        let at = |x: f32, y: f32| {
            let y = if reverse { height - y } else { y };
            point(origin.x + px(x * z), origin.y + px(y * z))
        };
        let mid = width / 2.;
        let left = node_width / 2.;
        let right = width - left;
        let mut path = PathBuilder::stroke(px(1.5 * z));
        path.move_to(at(mid, 4.));
        path.line_to(at(mid, 31.));
        path.move_to(at(left, 58.));
        path.line_to(at(left, 43.));
        path.curve_to(at(left + 12., 31.), at(left, 31.));
        path.line_to(at(right - 12., 31.));
        path.curve_to(at(right, 43.), at(right, 31.));
        path.line_to(at(right, 58.));
        if count == 3 {
            path.move_to(at(mid, 31.));
            path.line_to(at(mid, 58.));
        }
        if let Ok(path) = path.build() { window.paint_path(path, color(EDGE)); }
        let dot = at(mid, 31.);
        let radius = 2.3 * z;
        window.paint_quad(fill(gpui_kit::Bounds::new(point(dot.x - px(radius), dot.y - px(radius)), gpui_kit::size(px(radius * 2.), px(radius * 2.))), color(EDGE))
            .corner_radii(px(radius)));
    }).w(px(width * z)).h(px(height * z)).flex_none()
}

/// A small confirmation dialog in the `.ma-modal` style.
pub(super) type Run = Rc<dyn Fn(&mut Window, &mut App)>;

struct Ask { focus: FocusHandle, title: SharedString, body: Rc<dyn Fn() -> gpui_kit::Div>, buttons: Vec<(&'static str, Kind, Run)> }

impl Render for Ask {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let body = v_flex().child((self.body)());
        let footer = h_flex().children(self.buttons.iter().enumerate().map(|(index, (label, kind, run))| {
            let run = run.clone();
            action(("crew-ask", index), *label, None, *kind, false).on_click(move |_, window, cx| run(window, cx))
        }));
        frame("crew-ask", self.title.clone(), &self.focus, body, None, footer, window)
    }
}

pub(super) fn ask(title: String, body: impl Fn() -> gpui_kit::Div + 'static, buttons: Vec<(&'static str, Kind, Run)>, window: &mut Window, cx: &mut Context<Workspace>) {
    let view = cx.new(|cx| Ask { focus: cx.focus_handle(), title: title.into(), body: Rc::new(body), buttons });
    let focus = view.read(cx).focus.clone();
    open(view, 440., focus, window, cx);
}

struct FlowConfig {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    name: Entity<InputState>,
    limit: u8,
    timeout: u16,
    slots: [Slot; 2],
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl Render for FlowConfig {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let limits = [1u8, 2, 3];
        let timeouts = [5u16, 10, 15, 30];
        let pick = this.clone();
        let limit = select("crew-config-limit", limits.iter().map(|limit| limit.to_string().into()).collect(),
            limits.iter().position(|limit| *limit == self.limit).unwrap_or(0), false, &self.slots[0],
            move |index, _, cx| { pick.update(cx, |config, cx| { config.limit = limits[index]; cx.notify(); }).ok(); });
        let pick = this;
        let timeout = select("crew-config-timeout", timeouts.iter().map(|minutes| format!("{minutes} 分钟").into()).collect(),
            timeouts.iter().position(|minutes| *minutes == self.timeout).unwrap_or(1), false, &self.slots[1],
            move |index, _, cx| { pick.update(cx, |config, cx| { config.timeout = timeouts[index]; cx.notify(); }).ok(); });
        let body = v_flex()
            .child(field("团队名称", line_input(&self.name, "团队名称", window, cx)))
            .child(duo(field("最多并行", limit), field("整组限时", timeout), window));
        let footer = h_flex()
            .child(action("crew-config-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-config-ok", "确定", None, Kind::Primary, false).on_click(cx.listener(|config, _, window, cx| {
                let name = config.name.read(cx).value().trim().to_owned();
                if name.is_empty() || name.chars().count() > data::NAME_MAX {
                    config.error = Some("请填写团队名称（最多 50 字）。".into());
                    cx.notify();
                    return;
                }
                let (limit, timeout) = (config.limit, config.timeout);
                config.owner.update(cx, |this, cx| {
                    if let Some(flow) = &mut this.crew.flow {
                        flow.team.name = name;
                        flow.team.limit = limit;
                        flow.team.timeout = timeout;
                    }
                    this.flow_dirty(cx);
                }).ok();
                window.close_dialog(cx);
            })));
        frame("crew-flow-config", "团队设置", &self.focus, body, self.error.clone(), footer, window)
    }
}

struct StagePicker {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    stage: Option<usize>,
    roles: Vec<data::Role>,
    existing: usize,
    picked: Vec<usize>,
    condition: bool,
    approval: bool,
    share: bool,
    error: Option<SharedString>,
}

impl Render for StagePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let same = self.stage.is_some();
        let rows = self.roles.iter().enumerate().map(|(index, role)| {
            let on = self.picked.contains(&index);
            let this = this.clone();
            ends(h_flex(), index == 0, index + 1 == self.roles.len()).id(("crew-stage-pick", index)).test_support().w_full().gap(px(12.)).px(px(16.)).py(px(13.))
                .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                .tab_index(0).role(Role::CheckBox).aria_label(role.name.clone()).cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER))).focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(tick(on)).child(pic(glyph(role.glyph), hue(role.hue), true)).child(details(role.name.clone(), role.desc.clone()))
                .child(version(role.version))
                .on_click(move |_, _, cx| {
                    this.update(cx, |picker, cx| {
                        if let Some(at) = picker.picked.iter().position(|item| *item == index) { picker.picked.remove(at); } else { picker.picked.push(index); }
                        picker.error = None;
                        cx.notify();
                    }).ok();
                })
        }).collect::<Vec<_>>();
        let flag = |id: &'static str, on: bool, label: &'static str, apply: fn(&mut StagePicker)| {
            let this = this.clone();
            check(id, on, label, move |_, cx| { this.update(cx, |picker, cx| { apply(picker); cx.notify(); }).ok(); })
        };
        let body = v_flex()
            .child(small(if same { "和当前阶段的成员同时开始。" } else { "上一步成功后执行。选中多位成员时并行执行。" }))
            .child(v_flex().flex_none().rounded(px(14.)).border_1().border_color(color(theme::LINE)).overflow_hidden()
                .when(rows.is_empty(), |list| list.child(div().px(px(16.)).py(px(13.)).text_color(color(theme::MUTED)).text_size(px(12.5))
                    .child("没有可添加的智能体。")))
                .children(rows))
            .when(!same, |body| body
                .child(flag("crew-stage-condition", self.condition, "只有发现风险才执行", |picker| picker.condition = !picker.condition))
                .child(flag("crew-stage-approval", self.approval, "开始前等待我确认", |picker| picker.approval = !picker.approval))
                .child(flag("crew-stage-share", self.share, "允许传递上一步的结论", |picker| picker.share = !picker.share)));
        let footer = h_flex()
            .child(action("crew-stage-cancel", "取消", None, Kind::Ghost, false).on_click(|_, window, cx| window.close_dialog(cx)))
            .child(action("crew-stage-ok", "添加", None, Kind::Primary, false).on_click(cx.listener(|picker, _, window, cx| {
                let chosen: Vec<data::Role> = picker.picked.iter().filter_map(|index| picker.roles.get(*index).cloned()).collect();
                if chosen.is_empty() || chosen.len() + picker.existing > STAGE_MAX {
                    picker.error = Some("每个阶段需选择 1 到 3 位不同的成员。".into());
                    cx.notify();
                    return;
                }
                let seats: Vec<Seat> = chosen.iter().map(|role| Seat { pin: role.pin(), task: role.task.clone(), files: false }).collect();
                let (stage, condition, approval, share) = (picker.stage, picker.condition, picker.approval, picker.share);
                picker.owner.update(cx, |this, cx| {
                    let Some(flow) = &mut this.crew.flow else { return };
                    let target = match stage {
                        Some(index) => { flow.team.steps[index].seats.extend(seats); index }
                        None => {
                            let mut next = Stage::new(seats);
                            next.condition = condition;
                            next.approval = approval;
                            next.share = share;
                            flow.team.steps.push(next);
                            flow.team.steps.len() - 1
                        }
                    };
                    flow.changed = true;
                    let bottom = flow.scroll.max_offset().y;
                    if stage.is_none() { flow.scroll.set_offset(point(flow.scroll.offset().x, -bottom - px(400.))); }
                    this.flow_select(Some(Node::Stage(target)), window, cx);
                }).ok();
                window.close_dialog(cx);
            })));
        frame("crew-stage-picker", if same { "添加并行成员" } else { "添加下一步" }, &self.focus, body, self.error.clone(), footer, window)
    }
}
