//! Group chat views: the switch between a single chat and a group, the member
//! board, the thread's rounds and summaries, one member beside the thread, and
//! the dialogs that edit members or hand a summary to an Agent.

use super::*;

use agent_core::{ConversationId, GroupOrigin};
use gpui_kit::base::{A11yDisabledExt, TestSupportExt};
use gpui_kit::component::dialog::DialogEntrance;
use crate::widgets::running_label;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::text::TextView;
use gpui_kit::Animation;

use crate::group::{Answer, Dm, Entry, Group, GROUP_MAX, GROUP_MIN, NoteIcon, Seat, Stance, State, Who};

/// Below this pane width the side panel covers the thread instead of narrowing it.
pub(super) const SIDE_OVERLAY: f32 = 980.;
const TILES_NARROW: f32 = 560.;
const BOARD_NARROW: f32 = 560.;
const SEAT_HEIGHT: f32 = 104.;
const SEAT_ENTRANCE: Duration = Duration::from_millis(300);
const SELECTED_ROW: theme::Tone = theme::Tone::new(0x1d1a14, 0xfdf6e6);
const RADIO_RING: theme::Tone = theme::Tone::new(0x55555c, 0xb1b1ba);
const SIDE_CONTEXT: &str = "DolinaGroupSide";

/// Pane state for group chats: the seat model picker, the private line beside the thread.
pub(super) struct GroupUi {
    search: Entity<InputState>,
    /// The seat whose model picker is open.
    picker: Option<usize>,
    filter: Option<String>,
    rows: ScrollHandle,
    highlight: Option<(String, String)>,
    dm: Entity<TextareaState>,
    /// Whose draft the private line holds.
    dm_for: Option<(EntityId, String)>,
    tabs_scroll: ScrollHandle,
    feed: ScrollHandle,
    feed_focus: FocusHandle,
    reader_return: Option<FocusHandle>,
    pub(super) thread_height: Rc<std::cell::Cell<f32>>,
    /// The member and focus the feed last scrolled for.
    feed_for: Option<(EntityId, String, Option<Instant>)>,
    board: FocusHandle,
    /// When the single/group switch last moved, and which way.
    mode_switched: Option<(Instant, bool)>,
    /// The member shown while the side panel slides away.
    last_side: Option<String>,
}

impl GroupUi {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Pane>) -> (Self, Vec<Subscription>) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名称或 ID…"));
        let dm = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 7).submit_on_enter(true));
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => this.choose_seat_highlight(cx),
                InputEvent::Change => {
                    this.group_ui.highlight = None;
                    this.group_ui.rows.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&dm, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send_dm(window, cx),
                InputEvent::Change => this.dm_changed(cx),
                _ => {}
            }),
        ];
        let ui = GroupUi {
            search, picker: None, filter: None, rows: ScrollHandle::new(), highlight: None, dm, dm_for: None,
            tabs_scroll: ScrollHandle::new(), feed: ScrollHandle::new(), feed_for: None,
            feed_focus: cx.focus_handle().tab_stop(true), reader_return: None,
            thread_height: Rc::new(std::cell::Cell::new(0.)),
            board: cx.focus_handle(), mode_switched: None, last_side: None,
        };
        (ui, subscriptions)
    }
}

/// What a thread row needs to know about the pane around it.
#[derive(Clone, Copy)]
pub(super) struct RowFrame {
    /// Width of the row's content box.
    pub avail: f32,
    pub thread_width: f32,
    pub thread_height: f32,
}

pub(super) fn side_width(pane_width: f32) -> f32 {
    680.0_f32.min(if pane_width < SIDE_OVERLAY { pane_width } else { pane_width * 0.48 })
}

fn reader_scrollbar(scroll: &ScrollHandle) -> Scrollbar {
    Scrollbar::vertical(scroll).mode(ScrollbarMode::Always).styles(|styles| {
        styles.track(|style| style.width(px(8.)).bg(gpui_kit::transparent_black()))
            .thumb(|style| style.width(px(4.)).inset(px(2.)).radius(px(6.)).bg(color(theme::FAINT)))
    })
}

/// Route the wheel inside a clipped answer before the enclosing virtual list
/// handles it. GPUI's virtual list has its own scroll listener.
fn reader_wheel_layer(scroll: &ScrollHandle) -> impl IntoElement {
    let scroll = scroll.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui_kit::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let scroll = scroll.clone();
            window.on_mouse_event(move |event: &gpui_kit::ScrollEvent, phase, window, cx| {
                if !phase.capture() || !hitbox.should_handle_scroll(window) { return; }
                let offset = scroll.offset();
                let delta = event.delta.pixel_delta(window.line_height()).y;
                let max = scroll.max_offset().y;
                let next = (offset.y + delta).clamp(-max, px(0.));
                if next != offset.y {
                    scroll.set_offset(point(offset.x, next));
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    ).absolute().top_0().left_0().size_full()
}

/// Explicit keyboard scrolling for the focusable reader regions (buttons still
/// receive their own activation keys).
fn scroll_reader(event: &gpui_kit::KeyDownEvent, scroll: &ScrollHandle, window: &mut Window, cx: &mut App) {
    let step = (scroll.bounds().size.height - px(28.)).max(px(28.));
    let offset = scroll.offset();
    let max = scroll.max_offset().y;
    let y = match event.keystroke.key.as_str() {
        "up" => offset.y + px(34.),
        "down" => offset.y - px(34.),
        "pageup" => offset.y + step,
        "pagedown" => offset.y - step,
        "home" => px(0.),
        "end" => -max,
        _ => return,
    };
    scroll.set_offset(point(offset.x, y.clamp(-max, px(0.))));
    cx.stop_propagation();
    window.refresh();
}

// ---------------------------------------------------------------------------
// Small pieces
// ---------------------------------------------------------------------------

fn ease_out(t: f32) -> f32 {
    crate::timeline::ease(t.clamp(0., 1.), [0.2, 0.8, 0.2, 1.])
}

/// The prototype's `.b.sm`: 26px high, 12px medium text.
fn small(id: impl Into<gpui_kit::ElementId>, glyph: Option<Lucide>, label: impl Into<SharedString>) -> gpui_kit::Stateful<gpui_kit::Div> {
    let label = label.into();
    h_flex().id(id).flex_none().h(px(26.)).px(px(10.)).gap(px(8.)).rounded(px(7.)).border_1()
        .text_size(px(12.)).font_weight(FontWeight::MEDIUM).whitespace_nowrap().cursor_pointer()
        .role(Role::Button).aria_label(label.clone()).tab_index(0)
        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
        .when_some(glyph, |button, glyph| button.child(Icon::new(glyph).size(px(14.))))
        .child(label)
}

fn small_plain(id: impl Into<gpui_kit::ElementId>, glyph: Option<Lucide>, label: impl Into<SharedString>) -> gpui_kit::Stateful<gpui_kit::Div> {
    small(id, glyph, label).bg(color(theme::RAISED)).border_color(color(theme::LINE)).text_color(color(theme::TEXT_2))
        .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(theme::BORDER_HOVER)))
}

fn small_ghost(id: impl Into<gpui_kit::ElementId>, glyph: Option<Lucide>, label: impl Into<SharedString>) -> gpui_kit::Stateful<gpui_kit::Div> {
    small(id, glyph, label).border_color(gpui_kit::transparent_black()).text_color(color(theme::MUTED))
        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
}

fn small_primary(id: impl Into<gpui_kit::ElementId>, glyph: Option<Lucide>, label: impl Into<SharedString>) -> gpui_kit::Stateful<gpui_kit::Div> {
    small(id, glyph, label).bg(color(theme::ACCENT)).border_color(color(theme::ACCENT)).text_color(color(theme::ACCENT_INK))
        .hover(|style| style.bg(color(0xf6c058)))
}

/// Enter or Space on a focused control, like a native button.
pub(crate) fn on_press(element: gpui_kit::Stateful<gpui_kit::Div>, press: impl Fn(&mut Window, &mut App) + 'static) -> gpui_kit::Stateful<gpui_kit::Div> {
    let press = Rc::new(press);
    let key = press.clone();
    element
        .on_click(move |_, window, cx| { cx.stop_propagation(); press(window, cx) })
        .on_key_down(move |event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.keystroke.modifiers.platform {
                cx.stop_propagation();
                key(window, cx);
            }
        })
}

/// A member's Agent mark; an unknown Agent gets a plain square.
fn mark(who: &Who, size: f32) -> gpui_kit::Div {
    match who.kind() {
        Some(agent) => agents::mark(agent.setup(), size),
        None => div().size(px(size)).flex_none().rounded(px(5.)).bg(color(theme::RAISED_2)),
    }
}

/// The sidebar and tab mark of a group chat.
pub(crate) fn group_mark(size: f32) -> gpui_kit::Div {
    h_flex().size(px(size)).flex_none().justify_center().rounded(px(5.)).bg(color(theme::RAISED_2)).text_color(color(theme::TEXT_2))
        .child(Icon::new(Lucide::Users).size(px(11.)))
}

/// Up to three marks that overlap, then `+N`.
fn member_stack(members: &[Who], ring: theme::Tone) -> AnyElement {
    let ring = |element: gpui_kit::Div| element.shadow(vec![BoxShadow {
        color: color(ring), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false,
    }]);
    h_flex()
        .children(members.iter().take(3).enumerate().map(|(index, who)| ring(mark(who, 16.)).when(index > 0, |mark| mark.ml(px(-3.)))))
        .when(members.len() > 3, |stack| stack.child(ring(h_flex().size(px(16.)).ml(px(-3.)).flex_none().justify_center().rounded(px(5.))
            .bg(color(theme::RAISED_2)).text_color(color(theme::MUTED)).text_size(px(9.5)).font_weight(FontWeight::SEMIBOLD)
            .child(format!("+{}", members.len() - 3)))))
        .into_any_element()
}

fn took_text(ms: u64) -> String {
    let seconds = (ms / 1000).max(1);
    if seconds < 60 { format!("{seconds} 秒") } else { format!("{} 分 {} 秒", seconds / 60, seconds % 60) }
}

fn spent(took: Option<u64>, tokens: Option<u64>) -> String {
    match (took, tokens) {
        (Some(took), Some(tokens)) => format!("{} · {}", took_text(took), format_tokens(tokens)),
        (Some(took), None) => took_text(took),
        (None, Some(tokens)) => format_tokens(tokens),
        (None, None) => String::new(),
    }
}

fn round_title(n: usize, debate: bool, count: usize) -> (String, String) {
    if debate { (format!("第 {n} 轮 · 互相回应"), "每位成员读完其他人上一轮的回答再答".into()) }
    else { (format!("第 {n} 轮 · 各自回答"), format!("{count} 位成员互不可见")) }
}

fn tag(text: impl Into<SharedString>, tint: theme::Tone) -> gpui_kit::Div {
    h_flex().h(px(18.)).px(px(6.)).flex_none().rounded(px(9.)).text_size(px(11.)).whitespace_nowrap()
        .text_color(color(tint)).bg(alpha(tint, 0.12)).child(text.into())
}

fn host_tag() -> gpui_kit::Div {
    tag("主持", theme::ACCENT_TEXT).bg(alpha(theme::ACCENT, 0.12))
}

fn stance_tag(stance: Stance) -> gpui_kit::Div {
    tag(stance.label(), match stance { Stance::Shift => theme::BLUE, Stance::Add => theme::GREEN, Stance::Hold => theme::ORANGE })
}

/// Hover fades (.15s) for controls a row only shows on hover.
struct Fade {
    from: f32,
    over: bool,
    changed: Option<Instant>,
}

impl Fade {
    fn value(&self) -> (f32, bool) {
        let t = self.changed.map_or(1., |start| (start.elapsed().as_secs_f32() / 0.15).min(1.));
        let target = if self.over { 1. } else { 0. };
        (self.from + (target - self.from) * ease_out(t), t < 1.)
    }
}

fn fade(key: String, window: &mut Window, cx: &mut App) -> (Entity<Fade>, f32) {
    let state = window.use_keyed_state(key, cx, |_, _| Fade { from: 0., over: false, changed: None });
    let (value, moving) = state.read(cx).value();
    if cx.reduce_motion() { return (state.clone(), if state.read(cx).over { 1. } else { 0. }); }
    if moving { window.request_animation_frame(); }
    (state, value)
}

fn hover_to(state: &Entity<Fade>, over: bool, cx: &mut App) {
    state.update(cx, |fade, cx| if fade.over != over {
        fade.from = fade.value().0;
        fade.over = over;
        fade.changed = Some(Instant::now());
        cx.notify();
    });
}

fn pop(opened: Instant, window: &Window, cx: &App) -> (f32, f32) {
    let t = if cx.reduce_motion() { 1. } else { (opened.elapsed().as_secs_f32() / 0.22).min(1.) };
    if t < 1. { window.request_animation_frame(); }
    let eased = ease_out(t);
    let scale = 0.96 + 0.04 * eased;
    (scale, 6. * scale * (1. - eased))
}

fn dialog_frame(dialog: gpui_kit::component::dialog::Dialog, width: f32, opened: Instant, window: &Window, cx: &App) -> gpui_kit::component::dialog::Dialog {
    let (scale, travel) = pop(opened, window, cx);
    let unit = |value| px(value * scale);
    let room = f32::from(window.viewport_size().width) - 32.;
    dialog.centered().width(unit(width.min(room))).entrance(DialogEntrance::Fade).relative().top(px(travel))
        .close_button(false).on_ok(|_, _, _| false).p(unit(18.)).rounded(unit(16.)).border_color(color(theme::MENU_BORDER))
        .bg(color(theme::DIALOG)).shadow(vec![BoxShadow { color: theme::shadow(0.5, 0.16), offset: point(px(0.), unit(24.)),
            blur_radius: unit(60.), spread_radius: px(0.), inset: false }])
}

fn seat_effort(seat: &Seat, cx: &App) -> Effort {
    seat.effort.or_else(|| {
        let agent = seat.who.kind()?;
        let model = Group::models_for(agent, cx).into_iter().find(|model| model.provider == seat.who.provider && model.id == seat.who.model);
        model.and_then(|model| model.default_effort).or(cx.global::<AgentHost>().get(agent).default_effort)
    }).unwrap_or(Effort::Medium)
}

fn seat_efforts(seat: &Seat, cx: &App) -> Vec<Effort> {
    let Some(agent) = seat.who.kind() else { return Vec::new() };
    if agent == AgentKind::Pi { return vec![Effort::Off, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]; }
    Group::models_for(agent, cx).into_iter().find(|model| model.provider == seat.who.provider && model.id == seat.who.model)
        .map(|model| model.supported_efforts).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The pane: switch, board, composer pieces
// ---------------------------------------------------------------------------

impl Pane {
    fn group_session(&self, cx: &App) -> Option<Entity<Session>> {
        self.active_session().filter(|session| session.read(cx).group.is_some()).cloned()
    }

    /// 单聊 | 群聊, before the first message.
    pub(super) fn render_mode_switch(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let on = session.read(cx).group.is_some();
        let at = match self.group_ui.mode_switched {
            Some((started, to)) if !cx.reduce_motion() => {
                let t = (started.elapsed().as_secs_f32() / 0.26).min(1.);
                if t < 1. { window.request_animation_frame(); }
                let eased = ease_out(t);
                if to { eased } else { 1. - eased }
            }
            _ => if on { 1. } else { 0. },
        };
        let thumb_shadow = theme::shadow(0.25, 0.12);
        let choice = |group: bool, glyph: Lucide, label: &'static str, tip: &'static str| {
            let selected = group == on;
            let target = session.clone();
            on_press(h_flex().id(if group { "gs-mode-group" } else { "gs-mode-single" }).relative().w(px(86.)).h(px(28.)).px(px(14.))
                .justify_center().gap(px(6.)).rounded(px(8.)).text_size(px(13.)).cursor_pointer()
                .role(Role::Button).aria_label(label).aria_selected(selected).tab_index(0)
                .text_color(color(if selected { theme::TEXT } else { theme::MUTED }))
                .when(!selected, |button| button.hover(|style| style.text_color(color(theme::TEXT_2))))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
                .child(Icon::new(glyph).size(px(14.))).child(label),
                {
                    let owner = cx.entity().downgrade();
                    move |_, cx| {
                        if target.read(cx).group.is_some() == group { return; }
                        target.update(cx, |session, cx| session.set_group_mode(group, cx));
                        owner.update(cx, |pane, cx| { pane.group_ui.mode_switched = Some((Instant::now(), group)); cx.notify(); }).ok();
                    }
                }).test_support()
        };
        h_flex().id("gs-mode").relative().p(px(3.)).rounded(px(11.)).bg(color(theme::FIELD)).border_1().border_color(color(theme::LINE_SOFT))
            .role(Role::Group).aria_label("对话方式")
            .child(div().absolute().top(px(3.)).bottom(px(3.)).left(px(3. + 86. * at)).w(px(86.)).rounded(px(8.)).bg(color(theme::RAISED_2))
                .shadow(vec![BoxShadow { color: thumb_shadow, offset: point(px(0.), px(1.)), blur_radius: px(2.), spread_radius: px(0.), inset: false }]))
            .child(choice(false, Lucide::MessageCircle, "单聊", "一个 Agent 回答"))
            .child(choice(true, Lucide::Users, "群聊", "同一个问题问几个 Agent 和模型，再由主持人总结"))
            .into_any_element()
    }

    /// The composer's Agent button for a group: the member marks, then the count.
    pub(super) fn render_members_button(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        let members: Vec<Who> = session.read(cx).group.as_ref().map(|group| group.seats.iter().map(|seat| seat.who.clone()).collect()).unwrap_or_default();
        let tip = format!("群聊成员：{}", members.iter().map(Who::label).collect::<Vec<_>>().join("、"));
        let wide = self.width > 560.;
        let target = session.clone();
        Button::new("agent-picker").custom(picker_variant(color(theme::TEXT_2), cx))
            .h(px(28.)).pl(px(8.)).pr(px(8.)).rounded(px(8.)).text_size(px(13.)).tooltip(tip)
            .child(h_flex().gap(px(6.)).child(member_stack(&members, theme::RAISED))
                .when(wide, |row| row.child(format!("{} 位成员", members.len())))
                .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))))
            .on_click(cx.listener(move |this, _, window, cx| this.edit_members(&target, window, cx)))
            .into_any_element()
    }

    /// The composer's permission button for a group: members only read.
    pub(super) fn render_read_only_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let very_narrow = self.width < 480.;
        Button::new("mode-picker").custom(picker_variant(color(theme::SLATE), cx))
            .h(px(28.)).px(px(8.)).rounded(px(8.)).text_size(px(13.))
            .tooltip("群聊成员只读，不改动任何东西")
            .child(h_flex().gap(px(6.)).child(Icon::new(Lucide::Lock).size(px(14.)))
                .when(!very_narrow, |row| row.child("成员只读"))
                .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, |menu, _, _| {
                menu.label("群聊成员只读").item(PopupMenuItem::element(|_, _| div().w(px(276.)).py(px(4.)).text_size(px(12.5)).line_height(relative(1.55))
                    .text_color(color(theme::MUTED))
                    .child("成员可以读文件、搜索、跑只读命令，不改文件，也不需要你审批。要动手时，在总结上点「交给 Agent 执行」，开一个有权限的单聊。"))
                    .disabled(true)).min_w(px(300.))
            })
            .into_any_element()
    }

    /// Before the first message the seats sit on the page; afterwards they open in a dialog.
    pub(super) fn edit_members(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if !session.read(cx).group.as_ref().is_some_and(Group::started) {
            session.update(cx, |session, cx| {
                if let Some(group) = &mut session.group { group.board_flash = Some(Instant::now()); }
                cx.notify();
            });
            window.focus(&self.group_ui.board, cx);
            return;
        }
        let pane = cx.entity().downgrade();
        let target = session.clone();
        let view = cx.new(|cx| MembersDialog::new(pane, target, window, cx));
        let opened = Instant::now();
        let focus = view.read(cx).focus.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            let view = view.clone();
            dialog_frame(dialog, 780., opened, window, cx).content(move |content, _, _| content.min_h_0().child(view.clone()))
        });
        window.focus(&focus, cx);
    }

    // -- seat model picker ----------------------------------------------------

    fn seat_models(&self, cx: &App) -> Option<(usize, Seat, Vec<Model>)> {
        let index = self.group_ui.picker?;
        let session = self.group_session(cx)?;
        let seat = session.read(cx).group.as_ref()?.seats.get(index)?.clone();
        let models = Group::models_for(seat.who.kind()?, cx);
        Some((index, seat, models))
    }

    fn set_seat_picker(&mut self, seat: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.group_ui.picker = seat;
        if let Some((_, seat, models)) = self.seat_models(cx) {
            let current = models.iter().find(|model| model.provider == seat.who.provider && model.id == seat.who.model).cloned();
            self.group_ui.filter = current.as_ref().map(model_group);
            self.group_ui.highlight = None;
            self.group_ui.search.update(cx, |search, cx| search.set_value("", window, cx));
            let visible = self.seat_visible(cx);
            if let Some(position) = current.as_ref().and_then(|model| highlighted_position(&visible, Some(&model_key(model)))) {
                self.group_ui.rows.scroll_to_item(picker_row_index(&visible, position, self.group_ui.filter.is_none()));
            }
        }
        cx.notify();
    }

    fn seat_visible(&self, cx: &App) -> Vec<Model> {
        let query = self.group_ui.search.read(cx).value();
        self.seat_models(cx).map(|(_, _, models)| picker_models(&models, self.group_ui.filter.as_deref(), &query)).unwrap_or_default()
    }

    fn move_seat_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.seat_visible(cx);
        if visible.is_empty() { return; }
        let next = move_selection(highlighted_position(&visible, self.group_ui.highlight.as_ref()), delta, visible.len());
        self.group_ui.highlight = Some(model_key(&visible[next]));
        self.group_ui.rows.scroll_to_item(picker_row_index(&visible, next, self.group_ui.filter.is_none()));
        cx.notify();
    }

    fn choose_seat_highlight(&mut self, cx: &mut Context<Self>) {
        let visible = self.seat_visible(cx);
        if let Some(model) = highlighted_position(&visible, self.group_ui.highlight.as_ref()).and_then(|index| visible.get(index)).cloned() {
            self.choose_seat_model(model, cx);
        }
    }

    fn choose_seat_model(&mut self, model: Model, cx: &mut Context<Self>) {
        let (Some(index), Some(session)) = (self.group_ui.picker, self.group_session(cx)) else { return };
        session.update(cx, |session, cx| session.edit_group(cx, |group, _| {
            let agent = group.seats.get(index)?.who.kind()?;
            group.set_seat_model(index, agent, &model).err()
        }));
        self.group_ui.picker = None;
        cx.notify();
    }

    fn seat_picker_panel(&self, seat: &Seat, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(agent) = seat.who.kind() else { return div().into_any_element() };
        let pane = cx.entity();
        let (group_pane, model_pane, effort_pane, move_pane) = (pane.clone(), pane.clone(), pane.clone(), pane.clone());
        let note = h_flex().gap(px(6.)).min_w_0().child(agents::mark(agent.setup(), 16.))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.5))
                .text_color(color(theme::MUTED)).child(format!("{} · 群聊成员", agent.setup().name)))
            .into_any_element();
        picker_panel(PickerView {
            agent, swap:false, settings:false, follow:None,
            models: Group::models_for(agent, cx),
            current: Some((seat.who.provider.clone(), seat.who.model.clone())),
            effort: seat_effort(seat, cx),
            efforts: seat_efforts(seat, cx),
            note: Some(note),
            search: self.group_ui.search.clone(),
            search_focused: self.group_ui.search.read(cx).focus_handle(cx).is_focused(window),
            group: self.group_ui.filter.clone(),
            scroll: self.group_ui.rows.clone(),
            highlight: self.group_ui.highlight.clone(),
            width: (self.width - 32.).clamp(370., 660.),
            on_group: Rc::new(move |filter, window, cx| group_pane.update(cx, |pane, cx| {
                pane.group_ui.filter = filter;
                pane.group_ui.highlight = None;
                pane.group_ui.search.update(cx, |search, cx| { search.set_value("", window, cx); search.focus(window, cx); });
                cx.notify();
            })),
            on_model: Rc::new(move |model, _, cx| model_pane.update(cx, |pane, cx| pane.choose_seat_model(model, cx))),
            on_effort: Rc::new(move |level, _, cx| effort_pane.update(cx, |pane, cx| {
                let (Some(index), Some(session)) = (pane.group_ui.picker, pane.group_session(cx)) else { return };
                session.update(cx, |session, cx| session.edit_group(cx, |group, _| { group.set_seat_effort(index, level); None }));
            })),
            on_move: Rc::new(move |delta, cx| move_pane.update(cx, |pane, cx| pane.move_seat_highlight(delta, cx))),
        }, cx)
    }

    // -- the board ------------------------------------------------------------

    pub(super) fn render_board(&self, session: &Entity<Session>, in_dialog: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(group) = session.read(cx).group.as_ref() else { return div().into_any_element() };
        let seats = group.seats.clone();
        let host = group.host;
        let debate = group.debate;
        let flash = group.board_flash;
        let entered = group.seat_entered;
        let switched = group.mode_switched;
        let narrow = !in_dialog && self.width <= BOARD_NARROW;
        let gutter = if self.width <= COMPACT_WIDTH { 14. } else { 32. };
        let width = if in_dialog { 744. } else { CHAT_WIDTH.min(self.width - 2. * gutter) };
        let columns = if narrow { 2 } else { (((width + 8.) / 178.).floor() as usize).max(1) };
        let full = seats.len() >= GROUP_MAX;
        let few = seats.len() <= GROUP_MIN;
        let reduce = cx.reduce_motion();
        let usable: Vec<(AgentKind, Option<Who>, bool)> = if full { Vec::new() } else {
            let host = cx.global::<AgentHost>();
            AgentKind::BUILTIN.into_iter().filter(|agent| host.get(*agent).status != AgentStatus::Missing)
                .map(|agent| (agent, group.free_model(agent, None, cx), host.usable(agent))).collect()
        };

        // Every seat glows briefly after a preset or the composer's member button.
        let glow = flash.filter(|_| !reduce).map_or(0., |started| {
            let t = started.elapsed().as_secs_f32() / 1.1;
            if t >= 1. { return 0. }
            window.request_animation_frame();
            if t <= 0.45 { 1. } else { 1. - ease_out((t - 0.45) / 0.55) }
        });
        let host_seat = seats.get(host).map(|seat| self.render_seat(session, host, seat, true, few, entered, glow, window, cx));
        let mut cells: Vec<AnyElement> = seats.iter().enumerate().filter(|(index, _)| *index != host)
            .map(|(index, seat)| self.render_seat(session, index, seat, false, few, entered, glow, window, cx)).collect();
        if !full {
            let target = session.clone();
            let owner = cx.entity().downgrade();
            cells.push(Button::new("gs-add").accessibility_label("添加成员").custom(ButtonCustomVariant::new(cx).color(gpui_kit::transparent_black())
                    .foreground(color(theme::MUTED)).hover(color(theme::HOVER)).active(color(theme::HOVER)).hover_foreground(color(theme::TEXT_2)))
                .w_full().min_h(px(104.)).h_full().rounded(px(12.)).border_1().border_dashed().border_color(color(theme::LINE))
                .child(v_flex().items_center().gap(px(4.)).text_size(px(13.))
                    .child(Icon::new(Lucide::Plus).size(px(14.)))
                    .child("添加成员")
                    .child(div().text_size(px(11.5)).text_color(color(theme::FAINT)).child("同一个 Agent 可以换模型再加")))
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.label("添加哪个 Agent");
                    for (agent, free, usable) in &usable {
                        let (agent, usable) = (*agent, *usable);
                        let desc = if !usable { "不可用".to_owned() } else if let Some(who) = free { format!("先用 {}，接着选模型", who.name) } else { "可选模型都已在群里".to_owned() };
                        let target = target.clone();
                        let owner = owner.clone();
                        menu = menu.item(agent_item(agent, desc).disabled(!usable || free.is_none()).on_click(move |_, window, cx| {
                            let mut added = None;
                            target.update(cx, |session, cx| session.edit_group(cx, |group, app| { added = group.add_seat(agent, app); None }));
                            // The new seat's model picker opens right after it lands.
                            if let Some(index) = added {
                                let owner = owner.clone();
                                window.spawn(cx, async move |cx| {
                                    cx.background_executor().timer(Duration::from_millis(160)).await;
                                    cx.update(|window, cx| owner.update(cx, |pane, cx| pane.set_seat_picker(Some(index), window, cx)).ok()).ok();
                                }).detach();
                            }
                        }));
                    }
                    menu.min_w(px(240.))
                })
                .into_any_element());
        }
        let mut grid = v_flex().gap(px(8.));
        let mut cells = cells.into_iter();
        loop {
            let row: Vec<AnyElement> = cells.by_ref().take(columns).collect();
            if row.is_empty() { break; }
            let filler = columns - row.len();
            grid = grid.child(h_flex().gap(px(8.)).items_stretch()
                .children(row.into_iter().map(|cell| div().flex_1().min_w_0().flex().flex_col().child(cell)))
                .children((0..filler).map(|_| div().flex_1())));
        }

        let flow = |value: bool, title: &'static str, steps: &'static [&'static str]| {
            let on = debate == value;
            let target = session.clone();
            on_press(v_flex().id(if value { "gs-flow-debate" } else { "gs-flow-direct" }).flex_1().min_w_0().items_start().gap(px(7.)).px(px(12.)).py(px(10.))
                .rounded(px(11.)).border_1().cursor_pointer().role(Role::RadioButton).aria_selected(on).aria_label(title).tab_index(0)
                .border_color(if on { alpha(theme::ACCENT, 0.55) } else { color(theme::LINE_SOFT) })
                .bg(if on { color(theme::LANE).blend(alpha(theme::ACCENT, 0.05)) } else { color(theme::LANE) })
                .when(!on, |card| card.hover(|style| style.border_color(color(theme::LINE))))
                .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                .child(h_flex().gap(px(8.)).text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT))
                    .child(div().size(px(12.)).flex_none().rounded_full()
                        .when(on, |radio| radio.border(px(4.)).border_color(color(theme::ACCENT)))
                        .when(!on, |radio| radio.border(px(1.5)).border_color(color(theme::FAINT))))
                    .child(title))
                .child(h_flex().pl(px(20.)).gap(px(4.)).flex_wrap().text_size(px(11.5)).text_color(color(theme::FAINT))
                    .children(steps.iter().enumerate().flat_map(|(index, step)| {
                        let chip = h_flex().h(px(19.)).px(px(7.)).rounded(px(5.)).bg(color(theme::RAISED)).text_color(color(theme::MUTED)).child(*step).into_any_element();
                        if index == 0 { vec![chip] } else { vec![Icon::new(Lucide::ChevronRight).size(px(11.)).into_any_element(), chip] }
                    }))),
                move |_, cx| target.update(cx, |session, cx| session.edit_group(cx, |group, _| { group.set_debate(value); None }))).test_support()
        };
        let presets = Group::presets(cx);
        let preset_target = session.clone();
        let head = h_flex().min_h(px(26.)).gap(px(8.)).pl(px(2.)).text_size(px(12.5)).text_color(color(theme::FAINT))
            .child(div().text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child("主持人"))
            .child(div().flex_1())
            .child(Button::new("gs-preset").accessibility_label("常用组合").ghost().h(px(26.)).px(px(10.)).rounded(px(7.)).text_size(px(12.))
                .child(h_flex().gap(px(8.)).child(Icon::new(Lucide::Users).size(px(14.))).child("常用组合").child(Icon::new(Lucide::ChevronDown).size(px(12.))))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    menu = menu.label("常用组合");
                    for (name, members) in &presets {
                        let desc = members.iter().map(|who| format!("{} {}", who.agent_name(), who.short())).collect::<Vec<_>>().join(" · ");
                        let target = preset_target.clone();
                        let members = members.clone();
                        let name = *name;
                        menu = menu.item(PopupMenuItem::element(move |_, _| h_flex().w(px(288.)).gap(px(10.)).items_start().py(px(3.))
                            .child(Icon::new(Lucide::Users).size(px(16.)).flex_none().mt(px(2.)).text_color(color(theme::MUTED)))
                            .child(v_flex().flex_1().min_w_0().child(div().text_size(px(13.5)).child(name))
                                .child(div().w_full().line_clamp(3).overflow_hidden().text_size(px(12.)).line_height(px(16.))
                                    .text_color(color(theme::FAINT)).child(desc.clone()))))
                            .accessibility_label(name)
                            .on_click(move |_, _, cx| {
                                let members = members.clone();
                                target.update(cx, |session, cx| session.edit_group(cx, move |group, _| { group.apply_preset(members); None }));
                            }));
                    }
                    if presets.is_empty() { menu = menu.item(PopupMenuItem::new("可用的 Agent 不够组成常用组合").disabled(true)); }
                    menu.min_w(px(220.)).max_w(px(320.))
                }));
        // The board drops in when the group switch turns on.
        let shown = if in_dialog { 1. } else { entrance(switched.filter(|_| !reduce), Duration::from_millis(320), window, cx) };
        v_flex().id("gs-board").track_focus(&self.group_ui.board).role(Role::Group).aria_label("群聊成员").gap(px(10.))
            .relative().top(px(-6. * (1. - shown))).opacity(shown)
            .child(head)
            .child(h_flex().when(narrow, |row| row.flex_col().items_start()).gap(px(if narrow { 5. } else { 12. }))
                .child(div().when(narrow, |slot| slot.w_full()).when(!narrow, |slot| slot.w(px(240.))).flex_none().children(host_seat))
                .child(div().min_w_0().text_size(px(12.5)).line_height(relative(1.55)).text_color(color(theme::FAINT))
                    .child("不参与回答或互评。讨论结束后，主持人整理共识、分歧和下一步建议。")))
            .child(h_flex().min_h(px(26.)).pl(px(2.)).gap(px(4.)).text_size(px(12.5)).text_color(color(theme::FAINT))
                .child("答题成员").child(div().text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child(seats.len().saturating_sub(1).to_string()))
                .child(format!("/ {}", GROUP_MAX - 1)))
            .child(grid)
            .child(h_flex().when(narrow, |row| row.flex_col()).gap(px(8.)).items_stretch()
                .child(flow(false, "各自回答，直接总结", &["各自回答", "主持人总结"]))
                .child(flow(true, "先互相回应，再总结", &["各自回答", "互相回应", "主持人总结"])))
            .child(h_flex().gap(px(7.)).pl(px(2.)).text_size(px(12.)).text_color(color(theme::FAINT))
                .child(Icon::new(Lucide::Lock).size(px(12.)).flex_none())
                .child("成员只读：可以读文件、搜索、跑只读命令，不改任何东西。要动手时，在总结上点「交给 Agent 执行」。"))
            .test_support()
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_seat(&self, session: &Entity<Session>, index: usize, seat: &Seat, host: bool, few: bool, entered: Option<(usize, Instant)>,
        glow: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let who = seat.who.clone();
        let (hover, reveal) = fade(format!("gs-seat-{}-{index}", session.entity_id().as_u64()), window, cx);
        let seat_focus = window.use_keyed_state(format!("gs-seat-focus-{}-{index}", session.entity_id().as_u64()), cx,
            |_, cx| cx.focus_handle().tab_stop(false)).read(cx).clone();
        let reveal = if seat_focus.contains_focused(window, cx) && !seat_focus.is_focused(window) { 1. } else { reveal };
        let shown = entered.filter(|(seat, _)| *seat == index && !cx.reduce_motion())
            .map_or(1., |(_, started)| {
                let elapsed = started.elapsed();
                if elapsed < SEAT_ENTRANCE { window.request_animation_frame(); }
                ease_out(elapsed.as_secs_f32() / SEAT_ENTRANCE.as_secs_f32())
            });
        let scale = 0.95 + 0.05 * shown;
        let unit = move |value: f32| px(value * scale);
        let host_list = cx.global::<AgentHost>();
        let agents: Vec<(AgentKind, String, bool)> = AgentKind::BUILTIN.into_iter().filter(|agent| host_list.get(*agent).status != AgentStatus::Missing)
            .map(|agent| {
                let usable = host_list.usable(agent);
                let model = if Some(agent) == who.kind() { Some(who.clone()) } else {
                    session.read(cx).group.as_ref().and_then(|group| group.free_model(agent, Some(index), cx))
                };
                let desc = if !usable { "不可用".to_owned() } else { model.as_ref().map_or_else(|| "可选模型都已在群里".to_owned(), |who| who.name.clone()) };
                (agent, desc, usable && model.is_some())
            }).collect();
        let current = who.kind();
        let agent_target = session.clone();
        let agent_button = Button::new(("gs-agent", index)).custom(picker_variant(color(theme::TEXT), cx))
            .h(unit(26.)).pl(unit(2.)).pr(unit(6.)).ml(unit(-2.)).rounded(unit(7.)).text_size(unit(13.5)).min_w_0()
            .tooltip("换 Agent")
            .child(h_flex().gap(unit(8.)).min_w_0().font_weight(FontWeight::MEDIUM)
                .child(mark(&who, 16. * scale).rounded(unit(5.)).text_size(unit(10.5)))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(who.agent_name()))
                .child(Icon::new(Lucide::ChevronDown).size(unit(12.)).text_color(color(theme::FAINT))))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.check_side(gpui_kit::component::Side::Right).label("换成哪个 Agent");
                for (agent, desc, enabled) in &agents {
                    let agent = *agent;
                    let target = agent_target.clone();
                    menu = menu.item(agent_item(agent, desc.clone()).checked(Some(agent) == current).disabled(!enabled).on_click(move |_, _, cx| {
                        if Some(agent) == current { return; }
                        target.update(cx, |session, cx| session.edit_group(cx, |group, app| {
                            (!group.set_seat_agent(index, agent, app)).then(|| "这个 Agent 的可选模型都已在群里".to_owned())
                        }));
                    }));
                }
                menu.min_w(px(240.))
            });
        let host_target = session.clone();
        let remove_target = session.clone();
        let reveal_button = |id: &'static str, glyph: Lucide, label: &'static str, hover_text: theme::Tone| {
            h_flex().id((id, index)).flex_none().size(unit(22.)).justify_center().rounded(unit(7.)).cursor_pointer()
                .hover(move |style| style.bg(color(theme::HOVER)).text_color(color(hover_text)))
                .child(Icon::new(glyph).size(unit(13.)))
                .w(unit(22. * reveal)).opacity(reveal).overflow_hidden().text_color(color(theme::FAINT))
                .role(Role::Button).aria_label(label).tab_index(0)
                .focus_visible(move |style| style.w(unit(22.)).opacity(1.).bg(color(theme::HOVER)).text_color(color(theme::ACCENT_TEXT)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
        };
        let crown = if host {
            h_flex().id(("gs-crown", index)).h(unit(20.)).px(unit(7.)).gap(unit(4.)).flex_none().rounded(unit(10.)).text_size(unit(11.))
                .text_color(color(theme::ACCENT_TEXT)).bg(alpha(theme::ACCENT, 0.12))
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("主持人不参与回答或互评，只写总结").build(window, cx))
                .child(Icon::new(Lucide::Sparkle).size(unit(12.))).child("只总结").test_support().into_any_element()
        } else {
            on_press(reveal_button("gs-sethost", Lucide::Sparkle, "交换角色：这位只总结，原主持改为回答", theme::ACCENT_TEXT),
                move |_, cx| host_target.update(cx, |session, cx| session.edit_group(cx, |group, _| { group.set_host(index); None })))
                .into_any_element()
        };
        let remove = (!host).then(|| on_press(reveal_button("gs-x", Lucide::X, if few { "至少保留 2 位答题成员" } else { "移出群聊" }, theme::TEXT)
            .when(few, |button| button.invisible().tab_index(-1)),
            move |_, cx| remove_target.update(cx, |session, cx| session.edit_group(cx, |group, _| { group.remove_seat(index); None }))));

        let effort = seat_effort(seat, cx);
        let source = [who.source.clone(), format!("思考 {}", effort_label(effort))].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
        let open = self.group_ui.picker == Some(index);
        let owner = cx.entity().downgrade();
        let picker_seat = seat.clone();
        let picker_owner = cx.entity().downgrade();
        let model_button = Popover::new(("gs-model", index))
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger_style(StyleRefinement::default().w_full().min_w_0())
            .open(open)
            .track_focus(&self.group_ui.search.read(cx).focus_handle(cx))
            .on_open_change(move |open, window, cx| {
                owner.update(cx, |pane, cx| pane.set_seat_picker(open.then_some(index), window, cx)).ok();
            })
            .trigger(Trigger::new(move |open| {
                v_flex().id(("gs-model-trigger", index)).relative().w_full().min_w_0().items_start()
                    .gap(unit(1.)).py(unit(6.)).pl(unit(10.)).pr(unit(28.))
                    .rounded(unit(9.)).bg(color(theme::FIELD)).border(unit(1.)).cursor_pointer()
                    .border_color(color(if open { theme::BORDER_HOVER } else { theme::LINE_SOFT }))
                    .hover(|style| style.border_color(color(theme::BORDER_HOVER)))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("换模型和思考强度").build(window, cx))
                    .child(div().max_w_full().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(unit(13.)).line_height(unit(17.))
                        .text_color(color(theme::TEXT)).child(who.name.clone()))
                    .child(div().max_w_full().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(unit(11.5)).line_height(unit(16.))
                        .text_color(color(theme::FAINT)).child(source.clone()))
                    .child(div().absolute().right(unit(8.)).top(relative(0.5)).mt(unit(-6.)).text_color(color(theme::FAINT))
                        .child(Icon::new(Lucide::ChevronDown).size(unit(12.))))
                    .into_any_element()
            }))
            .content(move |_, window, cx| picker_owner.update(cx, |pane, cx| pane.seat_picker_panel(&picker_seat, window, cx)).unwrap_or_else(|_| div().into_any_element()));

        let base = color(theme::LANE);
        let card = v_flex().id(("gs-seat", index)).relative().w(relative(scale)).h(unit(SEAT_HEIGHT)).min_w_0()
            .gap(unit(8.)).py(unit(10.)).pr(unit(8.)).pl(unit(12.))
            .track_focus(&seat_focus)
            .rounded(unit(12.)).border(unit(1.))
            .border_color(if host { alpha(theme::ACCENT, 0.38) } else if reveal > 0.5 { color(theme::LINE) } else { color(theme::LINE_SOFT) })
            .bg(if host { linear_gradient(180., linear_color_stop(base.blend(alpha(theme::ACCENT, 0.07)), 0.), linear_color_stop(base, 0.7)) } else { base.into() })
            .when(glow > 0., |seat| seat.shadow(vec![BoxShadow { color: alpha(theme::ACCENT, 0.22 * glow), offset: point(px(0.), px(0.)),
                blur_radius: px(0.), spread_radius: unit(3.), inset: false }]))
            .opacity(shown)
            .on_hover(move |over, _, cx| hover_to(&hover, *over, cx))
            .child(h_flex().h(unit(26.)).gap(unit(2.)).min_w_0()
                .child(div().min_w_0().flex_shrink(1.).child(agent_button))
                .child(div().flex_1())
                .child(crown)
                .children(remove))
            .child(div().mr(unit(4.)).child(model_button))
            .test_support();
        v_flex().id(("gs-slot", index)).w_full().h(px(SEAT_HEIGHT)).items_center().justify_center()
            .child(card).test_support()
            .into_any_element()
    }

    // -- side panel -----------------------------------------------------------

    /// How far the side panel is open, and whom it shows.
    pub(super) fn side_state(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> (f32, Option<String>) {
        let Some(group) = session.read(cx).group.as_ref().filter(|group| group.started()) else { return (0., None) };
        let reduce = cx.reduce_motion();
        match group.side.clone().filter(|key| group.who(key).is_some()) {
            Some(key) => {
                self.group_ui.last_side = Some(key.clone());
                let opened = group.side_opened.filter(|_| !reduce);
                (entrance(opened, Duration::from_millis(300), window, cx), Some(key))
            }
            None => {
                let closing = group.side_closed.filter(|_| !reduce).map_or(0., |started| 1. - entrance(Some(started), Duration::from_millis(300), window, cx));
                let key = self.group_ui.last_side.clone().filter(|_| closing > 0.);
                (closing, key)
            }
        }
    }

    /// Keep the private line and the feed in step with the member shown.
    pub(super) fn prepare_side(&mut self, session: &Entity<Session>, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let marker = (session.entity_id(), key.to_owned());
        if self.group_ui.dm_for.as_ref() != Some(&marker) {
            let (draft, name) = {
                let group = session.read(cx).group.as_ref();
                (group.and_then(|group| group.drafts.get(key).cloned()).unwrap_or_default(),
                    group.and_then(|group| group.who(key)).map_or("Agent", |who| who.agent_name()))
            };
            self.group_ui.dm_for = Some(marker.clone());
            self.group_ui.dm.update(cx, |input, cx| {
                input.set_placeholder(format!("单独问 {name}…"), window, cx);
                input.set_value(draft, window, cx);
            });
        }
        let focus = session.read(cx).group.as_ref().and_then(|group| group.side_focus);
        let feed_marker = (marker.0, marker.1, focus.map(|(_, at)| at));
        if self.group_ui.feed_for.as_ref() != Some(&feed_marker) {
            self.group_ui.feed_for = Some(feed_marker);
            let position = focus.and_then(|(entry, _)| side_rows(session, key, cx).iter().position(|row| matches!(row, SideRow::Answer(id, _) if *id == entry)));
            match position {
                Some(position) => self.group_ui.feed.scroll_to_top_of_item(position),
                None => self.group_ui.feed.scroll_to_bottom(),
            }
        } else {
            let offset = self.group_ui.feed.offset().y;
            let bottom = self.group_ui.feed.max_offset().y;
            if f32::from(bottom + offset) < 24. { self.group_ui.feed.scroll_to_bottom(); }
        }
    }

    fn dm_changed(&mut self, cx: &mut Context<Self>) {
        let Some((id, key)) = self.group_ui.dm_for.clone() else { return };
        let Some(session) = self.tabs.iter().find(|session| session.entity_id() == id).cloned() else { return };
        let value = self.group_ui.dm.read(cx).value().to_string();
        session.update(cx, |session, _| if let Some(group) = &mut session.group {
            if value.is_empty() { group.drafts.remove(&key); } else { group.drafts.insert(key, value); }
        });
        cx.notify();
    }

    fn send_dm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, key)) = self.group_ui.dm_for.clone() else { return };
        let Some(session) = self.tabs.iter().find(|session| session.entity_id() == id).cloned() else { return };
        let text = self.group_ui.dm.read(cx).value().trim().to_string();
        if text.is_empty() { return; }
        let member = session.read(cx).group.as_ref().is_some_and(|group| group.respondents().any(|seat| seat.who.key() == key));
        if !member { return; }
        session.update(cx, |session, cx| session.send_dm(&key, text, cx));
        self.group_ui.dm.update(cx, |input, cx| { input.set_value("", window, cx); input.focus(window, cx); });
        self.group_ui.feed.scroll_to_bottom();
    }

    /// Open one member beside the thread.
    pub(crate) fn open_member(&mut self, session: &Entity<Session>, key: String, focus: Option<u64>, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = session.read(cx).group.as_ref().and_then(|group| {
            group.side_members().iter().position(|(member, _)| member.key() == key)
        }) {
            self.group_ui.tabs_scroll.scroll_to_item(index);
        }
        session.update(cx, |session, cx| session.open_side(key, focus, cx));
        if typing { self.group_ui.dm.update(cx, |input, cx| input.focus(window, cx)); }
        else if focus.is_some() { window.focus(&self.group_ui.feed_focus, cx); }
        cx.notify();
    }

    pub(super) fn close_member(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.group_session(cx) else { return false };
        if session.read(cx).group.as_ref().is_none_or(|group| group.side.is_none()) { return false; }
        session.update(cx, |session, cx| session.close_side(cx));
        if let Some(back) = self.group_ui.reader_return.take() { window.focus(&back, cx); }
        else { self.composer.update(cx, |composer, cx| composer.focus(window, cx)); }
        true
    }

    /// Ask about one open question from the summary.
    fn prefill(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.set_value(text.clone(), window, cx);
            let column = text.encode_utf16().count() as u32;
            composer.set_cursor_position(Position::new(0, column), window, cx);
            composer.focus(window, cx);
        });
    }

    pub(super) fn render_side(&self, session: &Entity<Session>, amount: f32, key: &str, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let overlay = self.width < SIDE_OVERLAY;
        let side_width = side_width(self.width);
        let reduce = cx.reduce_motion();
        let (members, host_key, swapped, focus) = {
            let group = session.read(cx).group.as_ref().expect("group");
            (group.side_members(), group.host_who().map(Who::key), group.side_swapped, group.side_focus)
        };
        let Some((who, removed)) = members.iter().find(|(who, _)| who.key() == key).cloned() else { return div().into_any_element() };
        let busy_keys: Vec<(String, bool, bool)> = {
            let group = session.read(cx).group.as_ref().expect("group");
            members.iter().map(|(who, _)| {
                let key = who.key();
                (key.clone(), group.member_busy(&key), group.dms_of(&key).any(|dm| dm.unseen))
            }).collect()
        };
        let tabs = members.iter().zip(busy_keys).enumerate().map(|(index, ((member, gone), (member_key, busy, fresh)))| {
            let on = member_key == key;
            let target = session.clone();
            let owner = cx.entity().downgrade();
            let tip = format!("{}{}", member.label(), if *gone { "（已移出群聊）" } else { "" });
            on_press(h_flex().id(("gs-tab", index)).h(px(30.)).flex_none().pl(px(6.)).pr(px(9.)).gap(px(6.)).rounded(px(8.))
                .text_size(px(12.5)).whitespace_nowrap().cursor_pointer().role(Role::Tab).aria_selected(on).aria_label(tip.clone()).tab_index(0)
                .text_color(color(if on { theme::TEXT } else { theme::MUTED }))
                .when(on, |tab| tab.bg(color(theme::RAISED_2)))
                .when(!on, |tab| tab.hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2))))
                .when(*gone, |tab| tab.opacity(0.55))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(mark(member, 16.))
                .child(member.short())
                .when(busy, |tab| tab.child(running_mark(10.)))
                .when(!busy && fresh, |tab| tab.child(div().size(px(6.)).rounded_full().bg(color(theme::ACCENT)))),
                move |window, cx| {
                    if on { return; }
                    let key = member_key.clone();
                    owner.update(cx, |pane, cx| pane.open_member(&target, key, None, false, window, cx)).ok();
                }).test_support()
        }).collect::<Vec<_>>();
        let is_host = !removed && host_key.as_deref() == Some(key);
        let single_target = session.clone();
        let single_who = who.clone();
        let single_owner = cx.entity().downgrade();
        let who_row = h_flex().flex_none().gap(px(10.)).pt(px(12.)).pr(px(14.)).pb(px(8.)).pl(px(16.))
            .child(mark(&who, 22.))
            .child(v_flex().min_w_0().line_height(relative(1.35))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(who.agent_name()))
                .child(div().text_size(px(12.)).text_color(color(theme::MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(who.name.clone())))
            .when(is_host, |row| row.child(host_tag()))
            .child(div().flex_1())
            .child(on_press(small_ghost("gs-side-single", Some(Lucide::MessageCircle), "转成单聊")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("带着群聊记录，和这一位开一个单聊").build(window, cx)),
                move |window, cx| {
                    let note = format!("从群聊「{}」接着聊。{} 已读过群聊记录、最新总结和你们的单独对话。", single_target.read(cx).title(), single_who.agent_name());
                    let (target, who) = (single_target.clone(), single_who.clone());
                    single_owner.update(cx, |pane, cx| pane.continue_single(&target, who, note, window, cx)).ok();
                }));

        let rows = side_rows(session, key, cx);
        let feed: Vec<AnyElement> = if rows.is_empty() {
            vec![div().py(px(24.)).w_full().text_center().text_size(px(13.)).text_color(color(theme::FAINT)).child("这一位还没有回答").into_any_element()]
        } else {
            rows.into_iter().map(|row| self.render_side_row(session, row, focus, window, cx)).collect()
        };
        let swap = swapped.filter(|_| !reduce).map_or(1., |started| entrance(Some(started), Duration::from_millis(220), window, cx));

        let draft_empty = self.group_ui.dm.read(cx).value().trim().is_empty();
        let dm_focused = self.group_ui.dm.read(cx).focus_handle(cx).contains_focused(window, cx);
        let owner = cx.entity().downgrade();
        let close_owner = owner.clone();
        let compose = if removed {
            v_flex().child(h_flex().gap(px(6.)).mt(px(7.)).mx(px(4.)).text_size(px(11.5)).text_color(color(theme::FAINT))
                .child(Icon::new(Lucide::Users).size(px(12.))).child("这一位已移出群聊，只能查看之前的回答"))
        } else {
            v_flex()
                .child(h_flex().items_end().gap(px(8.)).pt(px(7.)).pr(px(7.)).pb(px(7.)).pl(px(13.)).rounded(px(16.)).bg(color(theme::RAISED)).border_1()
                    .border_color(color(if dm_focused { theme::BORDER_HOVER } else { theme::LINE }))
                    .child(div().flex_1().min_w_0().py(px(1.)).child(Textarea::new(&self.group_ui.dm).appearance(false).xsmall()
                        .aria_label(format!("单独发给 {}", who.label())).text_size(px(13.5)).line_height(relative(1.5))))
                    .child(on_press(div().id("gs-dm-send").role(Role::Button).aria_label("发送").size(px(28.)).flex_none().rounded_full().flex().items_center().justify_center()
                        .bg(color(if draft_empty { theme::SEND_DISABLED } else { theme::ACCENT }))
                        .text_color(color(if draft_empty { theme::SEND_DISABLED_ICON } else { theme::ACCENT_INK }))
                        .when(!draft_empty, |send| send.tab_index(0).cursor_pointer())
                        .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("发送 ⏎").build(window, cx))
                        .child(Icon::new(Lucide::ArrowUp).size(px(15.))),
                        move |window, cx| { owner.update(cx, |pane, cx| pane.send_dm(window, cx)).ok(); }).a11y_disabled(draft_empty)))
                .child(h_flex().gap(px(6.)).mt(px(7.)).mx(px(4.)).text_size(px(11.5)).text_color(color(theme::FAINT))
                    .child(Icon::new(Lucide::Lock).size(px(12.))).child("只发给这一位，其他成员看不到；回复不会自动进总结"))
        };
        let opacity = (amount * 1.5).min(1.);
        let scroll = self.group_ui.feed.clone();
        v_flex().id("gc-side").key_context(SIDE_CONTEXT).absolute().top(px(TAB_BAR_HEIGHT)).bottom_0().right(px(-side_width * (1. - amount)))
            .w(px(side_width)).max_w(relative(1.)).bg(color(theme::PANEL)).border_l_1().border_color(color(theme::LINE))
            .opacity(opacity).occlude().role(Role::Group).aria_label("成员")
            .when(overlay, |panel| panel.shadow(vec![BoxShadow { color: theme::shadow(0.4, 0.12), offset: point(px(-12.), px(0.)), blur_radius: px(30.), spread_radius: px(0.), inset: false }]))
            .on_action(cx.listener(|this, _: &StopRun, window, cx| { this.close_member(window, cx); }))
            .child(h_flex().h(px(46.)).flex_none().gap(px(6.)).pl(px(10.)).pr(px(8.)).border_b_1().border_color(color(theme::LINE_SOFT))
                .child(h_flex().id("gs-tabs").role(Role::TabList).aria_label("成员").flex_1().min_w_0().gap(px(2.)).overflow_x_scroll()
                    .track_scroll(&self.group_ui.tabs_scroll).children(tabs).test_support())
                .child(on_press(icon_button("gc-side-close", Lucide::X, 28.).role(Role::Button).aria_label("关闭").tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("关闭 Esc").build(window, cx)),
                    move |window, cx| { close_owner.update(cx, |pane, cx| pane.close_member(window, cx)).ok(); })))
            .child(div().relative().left(px(6. * (1. - swap))).opacity(swap).child(who_row))
            .child(div().id("gs-reading").relative().left(px(6. * (1. - swap))).opacity(swap).flex_1().min_h_0()
                .child(v_flex().id("gs-feed").size_full().overflow_y_scroll().track_scroll(&self.group_ui.feed)
                    .track_focus(&self.group_ui.feed_focus).role(Role::Region).aria_label("全文和单独对话")
                    .border_1().border_color(gpui_kit::transparent_black()).focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                    .on_key_down(move |event, window, cx| scroll_reader(event, &scroll, window, cx))
                    .pt(px(6.)).pl(px(16.)).pr(px(24.)).pb(px(18.)).gap(px(16.)).children(feed).test_support())
                .child(reader_wheel_layer(&self.group_ui.feed))
                .child(reader_scrollbar(&self.group_ui.feed)))
            .child(div().flex_none().pt(px(8.)).px(px(12.)).pb(px(12.)).child(compose))
            .into_any_element()
    }

    fn render_side_row(&self, session: &Entity<Session>, row: SideRow, focus: Option<(u64, Instant)>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let copy_button = |id: u64, text: String, opacity: f32| on_press(icon_button(("gc-copy", id), Lucide::Copy, 22.).opacity(opacity)
            .text_color(color(theme::FAINT)).role(Role::Button).aria_label("复制").tab_index(0)
            .focus_visible(|style| style.opacity(1.).border_1().border_color(color(theme::ACCENT_TEXT)))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("复制").build(window, cx)),
            move |window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                window.push_notification("已复制", cx);
            });
        let body = |id: u64, text: &str, streaming: bool, cx: &mut Context<Self>| {
            let view = session.update(cx, |session, cx| session.group.as_mut().map(|group| group.view(id, text, streaming, cx)));
            div().w_full().text_size(px(14.)).line_height(relative(1.7)).text_color(color(theme::TEXT_2))
                .children(view.map(|view| TextView::new(&view).selectable(true).style(crate::timeline::prose_style())))
        };
        match row {
            SideRow::Answer(entry, answer) => {
                let (n, debate, count) = match session.read(cx).group.as_ref().and_then(|group| group.entry(entry)) {
                    Some(Entry::Round { n, debate, answers, .. }) => (*n, *debate, answers.len()),
                    _ => (0, false, 0),
                };
                let (title, _) = round_title(n, debate, count);
                let (hover, shown) = fade(format!("gs-ans-{}-{}", session.entity_id().as_u64(), answer.id), window, cx);
                let flash = focus.filter(|(id, _)| *id == entry && !cx.reduce_motion()).map_or(0., |(_, started)| {
                    let t = started.elapsed().as_secs_f32() / 1.4;
                    if t >= 1. { return 0. }
                    window.request_animation_frame();
                    if t <= 0.4 { 1. } else { 1. - (t - 0.4) / 0.6 }
                });
                let meta = match answer.state {
                    State::Queued => h_flex().child("排队中"),
                    State::Running => h_flex().child(running_label(("group-reader-sweep", answer.id), if answer.phase.is_empty() { "正在思考".to_owned() } else { answer.phase.clone() })),
                    State::Done => h_flex().child(spent(answer.took_ms, answer.tokens)),
                    State::Failed => h_flex().child("没有完成"),
                    State::Skipped => h_flex().child("已跳过"),
                    State::Stopped => h_flex().child("已停止"),
                };
                let done = answer.state == State::Done;
                v_flex().id(("gs-ans", answer.id)).gap(px(6.)).rounded(px(8.))
                    .when(flash > 0., |section| section.mx(px(-8.)).my(px(-6.)).px(px(8.)).py(px(6.)).bg(alpha(theme::ACCENT, 0.18 * flash)))
                    .on_hover(move |over, _, cx| hover_to(&hover, *over, cx))
                    .child(h_flex().min_h(px(22.)).gap(px(8.)).text_size(px(12.)).text_color(color(theme::FAINT))
                        .child(div().text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child(title))
                        .when_some(answer.stance, |label, stance| label.child(stance_tag(stance)))
                        .child(div().flex_1())
                        .child(meta.whitespace_nowrap().font_features(STATUS_DIGITS.clone()))
                        .when(done, |label| label.child(copy_button(answer.id, answer.text.clone(), shown))))
                    .child(if answer.state == State::Failed {
                        div().text_size(px(13.)).line_height(relative(1.6)).text_color(color(theme::TEXT_2)).child(answer.error.clone()).into_any_element()
                    } else {
                        body(answer.id, &answer.text, answer.state.busy(), cx).into_any_element()
                    })
                    .into_any_element()
            }
            SideRow::Dm(dm) if dm.mine => h_flex().justify_end()
                .child(div().max_w(relative(0.88)).px(px(13.)).py(px(8.)).rounded(px(15.)).bg(color(theme::USER_BG)).text_color(color(theme::USER_TEXT))
                    .text_size(px(13.5)).line_height(relative(1.6)).child(dm.text.clone()))
                .into_any_element(),
            SideRow::Dm(dm) => {
                let running = dm.state.busy();
                let (hover, shown) = fade(format!("gs-dm-{}-{}", session.entity_id().as_u64(), dm.id), window, cx);
                let meta = if dm.state == State::Queued {
                    h_flex().child("排队中")
                } else if running {
                    h_flex().child(running_label(("group-private-sweep", dm.id), dm.phase.clone()))
                } else if dm.state == State::Done { h_flex().child(spent(dm.took_ms, dm.tokens)) } else { h_flex().child("没有完成") };
                v_flex().id(("gs-dm", dm.id)).gap(px(6.)).pl(px(12.)).border_l_2().border_color(color(theme::LINE))
                    .on_hover(move |over, _, cx| hover_to(&hover, *over, cx))
                    .child(h_flex().min_h(px(22.)).gap(px(8.)).text_size(px(12.)).text_color(color(theme::FAINT))
                        .child(div().text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child("单独回复"))
                        .when(!running && !dm.merged && dm.state == State::Done, |label| label.child(div().text_color(color(theme::ACCENT_TEXT)).child("未进总结")))
                        .child(div().flex_1())
                        .child(meta.whitespace_nowrap().font_features(STATUS_DIGITS.clone()))
                        .when(!running, |label| label.child(copy_button(dm.id, dm.text.clone(), shown))))
                    .child(body(dm.id, &dm.text, running, cx))
                    .into_any_element()
            }
        }
    }

    // -- turning a summary into work ------------------------------------------

    /// A single chat with one member, carrying the group's record.
    pub(super) fn continue_single(&mut self, session: &Entity<Session>, who: Who, note: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = who.kind() else { return };
        let room = session.read(cx);
        let Some(id) = room.conversation_id() else { return };
        let origin = GroupOrigin { room: id, title: room.title().to_string() };
        let (cwd, title, carry) = (room.cwd.clone(), room.title().to_string(), room.carry_for(&who.key()));
        let effort = room.group.as_ref().and_then(|group| group.seats.iter().find(|seat| seat.who.key() == who.key())).and_then(|seat| seat.effort);
        let model = Group::models_for(agent, cx).into_iter().find(|model| model.provider == who.provider && model.id == who.model);
        let next = cx.new(|cx| {
            let mut next = Session::from_group_chat(cwd, agent, title, origin, carry, Some(note), cx);
            if let Some(model) = model { next.set_model(model, cx); }
            if let Some(effort) = effort { next.set_thinking(effort, cx); }
            next
        });
        let toast = format!("和 {} 单聊继续", who.label());
        self.with_workspace(window, cx, move |workspace, window, cx| workspace.start_from_group(next, None, toast, Lucide::MessageCircle, window, cx));
    }

    pub(super) fn open_execute(&mut self, session: &Entity<Session>, summary: u64, window: &mut Window, cx: &mut Context<Self>) {
        let projects = self.workspace.upgrade().map(|workspace| workspace.read(cx).project_choices()).unwrap_or_default();
        let view = cx.new(|cx| ExecuteDialog::new(session.clone(), summary, projects, window, cx));
        let opened = view.read(cx).opened;
        let focus = view.read(cx).focus.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            let view = view.clone();
            dialog_frame(dialog, 560., opened, window, cx).content(move |content, _, _| content.min_h_0().child(view.clone()))
        });
        window.focus(&focus, cx);
    }
}

fn agent_item(agent: AgentKind, desc: String) -> PopupMenuItem {
    let setup = agent.setup();
    PopupMenuItem::element(move |_, _| h_flex().flex_1().min_w_0().items_center().py(px(5.)).gap(px(10.))
        .child(agents::mark(setup, 16.).mt(px(2.)))
        .child(v_flex().flex_1().gap(px(2.)).child(div().text_size(px(13.5)).child(setup.name))
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(desc.clone()))))
        .accessibility_label(setup.name)
}

/// Round answers and private messages with one member, in the order they happened.
enum SideRow {
    Answer(u64, Answer),
    Dm(Dm),
}

fn side_rows(session: &Entity<Session>, key: &str, cx: &App) -> Vec<SideRow> {
    let Some(group) = session.read(cx).group.as_ref() else { return Vec::new() };
    let mut rows: Vec<(f64, SideRow)> = Vec::new();
    for (index, entry) in group.entries.iter().enumerate() {
        if let Entry::Round { id, answers, .. } = entry && let Some(answer) = answers.iter().find(|answer| answer.who.key() == key) {
            rows.push((index as f64, SideRow::Answer(*id, answer.clone())));
        }
    }
    for (order, dm) in group.dms_of(key).enumerate() {
        rows.push((dm.at as f64 - 0.5 + order as f64 / 1000., SideRow::Dm(dm.clone())));
    }
    rows.sort_by(|left, right| left.0.total_cmp(&right.0));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Members whose Agent or model matches what follows `@`.
pub(super) fn member_hits(session: &Entity<Session>, query: &str, cx: &App) -> Vec<Who> {
    let Some(group) = session.read(cx).group.as_ref().filter(|group| group.started()) else { return Vec::new() };
    let query = query.to_lowercase();
    group.respondents().map(|seat| seat.who.clone())
        .filter(|who| query.is_empty() || who.agent_name().to_lowercase().contains(&query) || who.name.to_lowercase().contains(&query)).collect()
}

// ---------------------------------------------------------------------------
// Thread rows
// ---------------------------------------------------------------------------

/// What a row reads from the room, copied out so the row can borrow the app freely.
struct Snapshot {
    entry: Entry,
    last: bool,
    born: Option<Instant>,
    side: Option<String>,
    host: Option<Who>,
    last_round: Option<u64>,
    latest_summary: Option<u64>,
    open_old: bool,
    members: Vec<Who>,
    pending: Vec<(String, u64)>,
    dm_counts: HashMap<String, (usize, bool, bool)>,
    title: String,
}

fn snapshot(session: &Entity<Session>, index: usize, cx: &App) -> Option<Snapshot> {
    let state = session.read(cx);
    let group = state.group.as_ref()?;
    let entry = group.entries.get(index)?.clone();
    let mut dm_counts: HashMap<String, (usize, bool, bool)> = HashMap::new();
    for dm in &group.dms {
        let counts = dm_counts.entry(dm.key.clone()).or_default();
        if dm.mine { counts.0 += 1; }
        if !dm.mine && dm.state == State::Done && !dm.merged { counts.1 = true; }
        if dm.state.busy() { counts.2 = true; }
    }
    Some(Snapshot {
        last: index + 1 == group.entries.len(),
        born: group.born.get(&entry.id()).copied(),
        side: group.side.clone(),
        host: group.host_who().cloned(),
        last_round: group.last_round(),
        latest_summary: group.latest_summary(),
        open_old: group.open_old.contains(&entry.id()),
        members: group.seats.iter().map(|seat| seat.who.clone()).collect(),
        pending: group.pending_dms().iter().map(|dm| (dm.key.clone(), dm.id)).collect(),
        dm_counts,
        title: state.title().to_string(),
        entry,
    })
}

pub(super) fn render_row(pane: &WeakEntity<Pane>, session: &Entity<Session>, index: usize, frame: RowFrame, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(snap) = snapshot(session, index, cx) else { return div().into_any_element() };
    let shown = entrance(snap.born.filter(|_| !cx.reduce_motion()), Duration::from_millis(320), window, cx);
    let last = snap.last;
    let body = match &snap.entry {
        Entry::User { id, text, count } => v_flex().w_full().max_w(px(CHAT_WIDTH)).mx_auto().items_end().gap(px(5.))
            .child(crate::timeline::user_message(*id, text.clone().into(), Vec::new(), session, false, window, cx))
            .child(h_flex().gap(px(6.)).pr(px(4.)).text_size(px(12.)).text_color(color(theme::FAINT))
                .child(Icon::new(Lucide::Users).size(px(12.))).child(format!("发给 {count} 位成员")))
            .into_any_element(),
        Entry::Round { id, n, debate, answers } => render_round(pane, session, &snap, *id, *n, *debate, answers, frame, window, cx),
        Entry::Summary { .. } => render_summary(pane, session, &snap, frame, cx),
        Entry::Note { icon, text, .. } => h_flex().w_full().max_w(px(CHAT_WIDTH)).mx_auto().gap(px(8.)).text_size(px(12.5)).text_color(color(theme::FAINT))
            .child(div().flex_1().mr(px(4.)).border_t_1().border_dashed().border_color(color(theme::LINE)))
            .child(Icon::new(match icon { NoteIcon::Refresh => Lucide::RefreshCw, NoteIcon::Play => Lucide::Play, NoteIcon::Users => Lucide::Users }).size(px(12.)))
            .child(text.clone())
            .child(div().flex_1().ml(px(4.)).border_t_1().border_dashed().border_color(color(theme::LINE)))
            .into_any_element(),
    };
    div().w_full().relative().top(px((1. - shown) * 8.)).opacity(shown)
        .when(index == 0, |row| row.pt(px(6.)))
        .pb(px(if last { 20. } else { 16. }))
        .child(body)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_round(pane: &WeakEntity<Pane>, session: &Entity<Session>, snap: &Snapshot, round: u64, n: usize, debate: bool, answers: &[Answer],
    frame: RowFrame, window: &mut Window, cx: &mut App) -> AnyElement {
    let narrow = frame.thread_width <= TILES_NARROW;
    let width = frame.avail;
    let count = answers.len();
    let columns = round_columns(count, frame);
    let height = (frame.thread_height - 78.).max(180.);
    let (title, sub) = round_title(n, debate, count);
    let running = answers.iter().any(|answer| answer.state.busy());
    let done = answers.iter().filter(|answer| answer.state == State::Done).count();
    let early = running && done >= 1;
    let target = session.clone();
    let head = h_flex().min_h(px(28.)).gap(px(8.)).text_size(px(12.5)).text_color(color(theme::FAINT))
        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT_2)).whitespace_nowrap().child(title))
        .when(!narrow, |head| head.child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(sub)))
        .child(div().flex_1())
        .when(early, |head| head.child(on_press(small_ghost(("gc-sum-now", round), None, "不等了，先总结")
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(format!("停止还在回答的成员，用已完成的 {done} 份回答总结")).build(window, cx)),
            move |_, cx| target.update(cx, |session, cx| session.summarize_now(round, cx)))));
    let is_last_round = snap.last_round == Some(round);
    let mut tiles: Vec<AnyElement> = answers.iter()
        .map(|answer| render_tile(pane, session, snap, round, answer, is_last_round, height, window, cx)).collect();
    let mut grid = v_flex().gap(px(12.));
    let mut rest = tiles.drain(..);
    loop {
        let row: Vec<AnyElement> = rest.by_ref().take(columns).collect();
        if row.is_empty() { break; }
        let filler = columns - row.len();
        grid = grid.child(h_flex().gap(px(12.)).items_stretch()
            .children(row.into_iter().map(|tile| div().flex_1().min_w_0().child(tile)))
            .children((0..filler).map(|_| div().flex_1().min_w_0())));
    }
    v_flex().w(px(width)).mx_auto().gap(px(10.)).child(head).child(grid).into_any_element()
}

fn round_columns(count: usize, frame: RowFrame) -> usize {
    let wanted = match count {
        4 if frame.thread_width <= 1179. => 2,
        5 if frame.thread_width <= 1461. => 3,
        _ => count.max(1),
    };
    let fits = (((frame.avail + 12.) / 282.).floor() as usize).max(1);
    wanted.min(fits)
}

#[allow(clippy::too_many_arguments)]
fn render_tile(pane: &WeakEntity<Pane>, session: &Entity<Session>, snap: &Snapshot, round: u64, answer: &Answer, is_last_round: bool,
    height: f32, window: &mut Window, cx: &mut App) -> AnyElement {
    let key = answer.who.key();
    let on = snap.side.as_deref() == Some(key.as_str());
    let failed = answer.state == State::Failed;
    let (hover, reveal) = fade(format!("gc-tile-{}-{}", session.entity_id().as_u64(), answer.id), window, cx);
    let scrolling = session.read(cx).group.as_ref().expect("group").answer_scroll(answer.id);
    let scroll = &scrolling.handle;
    let paused = scrolling.paused();
    let live = answer.state.busy();
    scrolling.streaming.set(scrolling.streaming.get() || live);
    let owner = session.entity_id().as_u64();
    let region_focus = window.use_keyed_state(format!("gc-answer-focus-{owner}-{}", answer.id), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let body = if failed {
        div().text_size(px(13.)).line_height(relative(1.6)).text_color(color(theme::TEXT_2)).child(answer.error.clone()).into_any_element()
    } else if !answer.text.is_empty() {
        let view = session.update(cx, |session, cx| session.group.as_mut().map(|group| group.answer_view(answer.id, &answer.text, live, cx)));
        v_flex().w_full().min_w_0().text_size(px(14.)).line_height(relative(1.7)).text_color(color(theme::TEXT_2))
            .children(view.map(|view| TextView::new(&view).selectable(true).style(
                crate::timeline::prose_style().paragraph_gap(gpui_kit::rems(0.5)).heading_font_size(|_, base| base * 1.1))))
            .when(live, |body| body.child(div().w(px(7.)).h(px(15.)).rounded(px(1.)).bg(color(theme::ACCENT))))
            .into_any_element()
    } else if answer.state.busy() {
        div().text_size(px(13.)).text_color(color(theme::FAINT))
            .child(if answer.state == State::Queued {
                div().child("排队中…").into_any_element()
            } else {
                let phase = if answer.phase.is_empty() { "正在思考" } else { &answer.phase };
                running_label(("gc-tile-phase", answer.id), format!("{phase}…"))
            }).into_any_element()
    } else {
        div().text_size(px(13.)).text_color(color(theme::FAINT)).child("没有回答").into_any_element()
    };
    let status = match answer.state {
        State::Queued => h_flex().child("排队中"),
        State::Running => h_flex().child(running_label(("gc-phase-sweep", answer.id),
            if answer.phase.is_empty() { "正在思考".to_owned() } else { answer.phase.clone() })),
        State::Failed => h_flex().gap(px(6.)).text_color(color(theme::RED)).child(Icon::new(Lucide::X).size(px(12.))).child("没有完成"),
        State::Skipped => h_flex().child("已跳过"),
        State::Stopped => h_flex().child("已停止"),
        State::Done => h_flex().child(spent(answer.took_ms, answer.tokens)),
    };
    let (asked, pending, talking) = if is_last_round { snap.dm_counts.get(&key).copied().unwrap_or_default() } else { (0, false, false) };
    let badge = (asked > 0).then(|| h_flex().id(("gc-dmb", answer.id)).h(px(19.)).px(px(7.)).gap(px(4.)).rounded(px(10.)).text_size(px(11.))
        .text_color(color(if pending { theme::ACCENT_TEXT } else { theme::MUTED }))
        .bg(if pending { alpha(theme::ACCENT, 0.12) } else { color(theme::RAISED_2) })
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(if pending { "单独聊过，有回复还没进总结".to_owned() } else { format!("单独聊过 {asked} 次") }).build(window, cx))
        .child(if talking { running_mark(9.) } else { Icon::new(Lucide::MessageCircle).size(px(12.)).into_any_element() })
        .child(asked.to_string()));
    let retry_target = session.clone();
    let read_focus = window.use_keyed_state(format!("gc-read-focus-{owner}-{}", answer.id), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let tail = if failed {
        let index = session.read(cx).group.as_ref().and_then(|group| group.round(round))
            .and_then(|answers| answers.iter().position(|a| a.id == answer.id)).unwrap_or(0);
        on_press(small_plain(("gc-retry", answer.id), Some(Lucide::RefreshCw), "重试"),
            move |_, cx| retry_target.update(cx, |session, cx| session.retry_answer(round, index, cx))).into_any_element()
    } else {
        let pane = pane.clone();
        let back = read_focus.clone();
        let target = session.clone();
        let who = key.clone();
        let label = format!("查看全文：{}", answer.who.label());
        on_press(small_ghost(("gc-read", answer.id), None, "查看全文").track_focus(&read_focus).h(px(24.)).px(px(4.)).gap(px(4.))
            .aria_label(label).child(Icon::new(Lucide::ChevronRight).size(px(12.))),
            move |window, cx| {
                let (target, who, back) = (target.clone(), who.clone(), back.clone());
                pane.update(cx, |pane, cx| {
                    pane.group_ui.reader_return = Some(back);
                    pane.open_member(&target, who, Some(round), false, window, cx);
                }).ok();
            }).test_support().into_any_element()
    };
    let wheel = scroll.clone();
    let latest = scroll.clone();
    let scroll = scroll.clone();
    let follow_owner = pane.clone();
    let extent = scrolling.clone();
    let back = region_focus.clone();
    v_flex().id(("gc-tile", answer.id)).relative().w_full().min_w_0().gap(px(9.)).pt(px(14.)).px(px(16.)).pb(px(10.))
        .h(px(height)).rounded(px(12.)).border_1()
        .bg(color(if reveal > 0.5 { theme::RAISED } else { theme::LANE }))
        .border_color(if on { alpha(theme::ACCENT, 0.6) } else if failed { alpha(theme::RED, 0.35) } else if reveal > 0.5 { color(theme::LINE) } else { color(theme::LINE_SOFT) })
        .when(on, |tile| tile.shadow(vec![BoxShadow { color: alpha(theme::ACCENT, 0.1), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(3.), inset: false }]))
        .on_hover(move |over, _, cx| hover_to(&hover, *over, cx))
        .child(h_flex().gap(px(9.)).min_w_0()
            .child(mark(&answer.who, 22.))
            .child(v_flex().flex_1().min_w_0().line_height(relative(1.35))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT)).whitespace_nowrap().child(answer.who.agent_name()))
                .child(div().text_size(px(12.)).text_color(color(theme::MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(answer.who.name.clone())))
            .when_some(answer.stance, |head, stance| head.child(stance_tag(stance))))
        .child(div().relative().flex_1().min_h_0()
            .child(div()
                .on_children_prepainted(move |_, _, cx| {
                    let max = extent.handle.max_offset().y;
                    let old_max = extent.last_extent.replace(max);
                    let offset = extent.handle.offset();
                    if extent.streaming.get() && max > old_max && old_max + offset.y <= px(8.) && max + offset.y > px(0.5) {
                        let handle = extent.handle.clone();
                        let pane = follow_owner.clone();
                        cx.defer(move |cx| {
                            // A wheel/drag after layout always wins over following the stream.
                            if handle.offset() == offset && handle.max_offset().y == max {
                                handle.set_offset(point(offset.x, -max));
                                pane.update(cx, |_, cx| cx.notify()).ok();
                            }
                        });
                    }
                })
                .id(("gc-answer-body", answer.id)).size_full().overflow_y_scroll().track_scroll(&scroll)
                .track_focus(&region_focus).role(Role::Region).aria_label(format!("{}的回答", answer.who.label()))
                .border_1().border_color(gpui_kit::transparent_black()).focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                .pt(px(4.)).pr(px(8.)).pb(px(5.))
                .on_key_down(move |event, window, cx| scroll_reader(event, &wheel, window, cx))
                .child(body).test_support())
            .child(reader_wheel_layer(&scroll))
            .child(reader_scrollbar(&scroll)))
        .child(h_flex().min_h(px(24.)).gap(px(8.)).text_size(px(12.)).text_color(color(theme::FAINT)).whitespace_nowrap()
            .child(status.font_features(STATUS_DIGITS.clone()))
            .child(div().flex_1())
            .children(badge)
            .when(paused, |footer| footer.child(on_press(small_ghost(("gc-latest", answer.id), Some(Lucide::ChevronDown), "回到最新")
                .h(px(24.)).px(px(4.)).gap(px(4.)).text_color(color(theme::ACCENT_TEXT)),
                move |window, cx| {
                    window.focus(&back, cx);
                    latest.scroll_to_bottom();
                    latest.set_offset(point(px(0.), -latest.max_offset().y));
                    window.refresh();
                }).test_support()))
            .child(tail))
        .test_support().into_any_element()
}

fn render_summary(pane: &WeakEntity<Pane>, session: &Entity<Session>, snap: &Snapshot, frame: RowFrame, cx: &mut App) -> AnyElement {
    let Entry::Summary { id, v, basis, host, people, missing, state, legacy, error, .. } = &snap.entry else { return div().into_any_element() };
    let id = *id;
    let latest = snap.latest_summary == Some(id);
    let narrow = frame.thread_width <= BOARD_NARROW;
    let column = |element: gpui_kit::Div| element.w_full().max_w(px(840.)).mx_auto();
    let toggle = session.clone();
    if !latest && !snap.open_old {
        return column(h_flex()).gap(px(8.)).px(px(2.)).text_size(px(12.5)).text_color(color(theme::FAINT))
            .child(Icon::new(Lucide::Sparkle).size(px(12.)))
            .child(format!("第 {v} 版总结 · 已被新版本取代"))
            .child(on_press(small_ghost(("gc-old", id), None, "查看"), move |_, cx| toggle.update(cx, |session, cx| session.toggle_old_summary(id, cx))))
            .into_any_element();
    }
    let by = h_flex().gap(px(6.)).flex_none().whitespace_nowrap().text_size(px(12.)).text_color(color(theme::MUTED))
        .child(mark(host, 16.)).when(!narrow, |by| by.child(host.label()));
    let head = h_flex().gap(px(9.)).min_w_0().text_size(px(12.)).text_color(color(theme::MUTED))
        .child(h_flex().flex_none().size(px(26.)).justify_center().rounded(px(8.))
            .bg(if latest { alpha(theme::ACCENT, 0.10) } else { color(theme::LANE) })
            .child(Icon::new(Lucide::Sparkle).size(px(14.)).text_color(color(if latest { theme::ACCENT_TEXT } else { theme::MUTED }))))
        .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_size(px(13.)).text_color(color(theme::TEXT_2)).child("主持总结"))
        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("第 {v} 版 · {basis}")))
        .child(div().flex_1())
        .child(by)
        .when(!latest, |head| head.child(on_press(small_ghost(("gc-old", id), None, "收起"),
            move |_, cx| toggle.update(cx, |session, cx| session.toggle_old_summary(id, cx)))));
    let text = snap.entry.summary_markdown().unwrap_or_default();
    let card = column(v_flex()).pt(px(16.)).pb(px(6.)).gap(px(16.)).child(head);
    if state.busy() && text.trim().is_empty() {
        let bar = |index: usize, width: gpui_kit::DefiniteLength| div().id(("gc-sk", index)).relative().h(px(10.)).w(width).rounded(px(5.)).overflow_hidden().bg(color(theme::RAISED))
            .child(div().absolute().top_0().bottom_0().w(relative(0.34))
                .bg(linear_gradient(90., linear_color_stop(alpha(theme::RAISED_2, 0.), 0.), linear_color_stop(alpha(theme::RAISED_2, 0.), 1.)))
                .bg(color(theme::RAISED_2)).opacity(0.9)
                .with_animation(("gc-sk-move", index), Animation::new(Duration::from_millis(1600)).repeat(), |shine, t| shine.left(relative(-0.34 + 1.34 * t))));
        return card.child(v_flex().gap(px(10.)).pb(px(4.))
                .child(div().text_size(px(13.5)).text_color(color(theme::FAINT))
                    .child(running_label(("gc-wait", id), "正在整理这轮讨论…")))
                .child(v_flex().gap(px(8.)).child(bar(0, relative(0.88))).child(bar(1, relative(0.56)))))
            .into_any_element();
    }
    if *state == State::Failed || *state == State::Stopped {
        let retry = session.clone();
        return card.child(h_flex().gap(px(8.)).text_size(px(13.)).text_color(color(theme::TEXT_2))
                .child(Icon::new(Lucide::TriangleAlert).size(px(14.)).text_color(color(theme::RED)))
                .child(div().flex_1().min_w_0().child(if error.is_empty() { "这版总结没有完成".to_owned() } else { error.clone() }))
                .when(latest, |row| row.child(on_press(small_plain(("gc-sum-retry", id), Some(Lucide::RefreshCw), "重新总结"),
                    move |_, cx| retry.update(cx, |session, cx| session.merge_dms(cx))))))
            .into_any_element();
    }
    let mut card = card;
    if !missing.is_empty() {
        let names = missing.iter().filter_map(|index| people.get(*index)).map(Who::label).collect::<Vec<_>>().join("、");
        card = card.child(h_flex().gap(px(6.)).text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT))
            .child(Icon::new(Lucide::TriangleAlert).size(px(12.)).flex_none()).child(format!("{names} 没有完成，这版总结没有纳入")));
    }
    let view = session.update(cx, |session, cx| session.group.as_mut().map(|group| group.view(id, &text, state.busy(), cx)));
    card = card.child(div().id(("gc-summary-prose", id)).w_full().min_w_0().text_size(px(15.)).line_height(relative(1.8)).text_color(color(theme::TEXT))
        .children(view.map(|view| TextView::new(&view).selectable(true).style(crate::timeline::prose_style()))).test_support());
    // While the host is writing, render new text without offering to execute a partial result.
    if state.busy() { return card.into_any_element(); }
    if latest && !snap.pending.is_empty() {
        let mut names: Vec<String> = Vec::new();
        for (key, _) in &snap.pending {
            let who = snap.members.iter().find(|who| who.key() == *key).map(|who| format!("{} · {}", who.agent_name(), who.short()));
            if let Some(who) = who && !names.contains(&who) { names.push(who); }
        }
        let merge = session.clone();
        card = card.child(h_flex().gap(px(8.)).py(px(7.)).pl(px(10.)).pr(px(8.)).rounded(px(9.)).bg(alpha(theme::ACCENT, 0.07))
            .text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT))
            .child(Icon::new(Lucide::MessageCircle).size(px(14.)))
            .child(div().flex_1().min_w_0().child(format!("{} 的 {} 条单独回复还没进总结", names.join("、"), snap.pending.len())))
            .child(on_press(small_plain(("gc-merge", id), None, "更新总结"), move |_, cx| merge.update(cx, |session, cx| session.merge_dms(cx)))));
    }
    if latest {
        let again = session.clone();
        let members: Vec<(Who, bool)> = if snap.members.is_empty() { people.iter().map(|who| (who.clone(), false)).collect() }
            else { snap.members.iter().map(|who| (who.clone(), snap.host.as_ref().is_some_and(|host| host.key() == who.key()))).collect() };
        let continue_pane = pane.clone();
        let continue_session = session.clone();
        let title = snap.title.clone();
        let version = *v;
        let continue_button = Button::new(("gc-continue", id)).ghost().h(px(26.)).px(px(10.)).rounded(px(7.)).text_size(px(12.))
            .tooltip("带着总结，和一位成员单聊")
            .child(h_flex().gap(px(8.)).font_weight(FontWeight::MEDIUM).child(Icon::new(Lucide::MessageCircle).size(px(14.))).child("转成单聊继续"))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.label("带着这版总结，和谁继续");
                for (who, is_host) in &members {
                    let desc = format!("{}{}", who.name, if *is_host { " · 主持人" } else { "" });
                    let (pane, session, who, title) = (continue_pane.clone(), continue_session.clone(), who.clone(), title.clone());
                    let item_who = who.clone();
                    menu = menu.item(PopupMenuItem::element(move |_, _| h_flex().flex_1().min_w_0().py(px(5.)).gap(px(10.))
                        .child(mark(&item_who, 16.).mt(px(2.)))
                        .child(v_flex().flex_1().gap(px(2.)).child(div().text_size(px(13.5)).child(item_who.agent_name()))
                            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(desc.clone()))))
                        .on_click(move |_, window, cx| {
                            let note = format!("从群聊「{title}」接着聊。{} 已读过群聊记录和第 {version} 版总结。", who.agent_name());
                            let (session, who) = (session.clone(), who.clone());
                            pane.update(cx, |pane, cx| pane.continue_single(&session, who, note, window, cx)).ok();
                        }));
                }
                menu.min_w(px(240.))
            });
        let execute_pane = pane.clone();
        let execute_session = session.clone();
        let legacy_reply = legacy.as_ref().filter(|old| !old.ask.is_empty()).map(|old| {
            let questions = old.ask.clone();
            let owner = pane.clone();
            Button::new(("gc-reply", id)).ghost().h(px(26.)).px(px(10.)).rounded(px(7.)).text_size(px(12.)).label("回答…")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    menu = menu.label("回答哪一个问题？");
                    for question in &questions {
                        let owner = owner.clone();
                        let text = format!("关于「{}」：", question.trim_end_matches(['？', '?']));
                        menu = menu.item(PopupMenuItem::new(question.clone()).on_click(move |_, window, cx| {
                            owner.update(cx, |pane, cx| pane.prefill(text.clone(), window, cx)).ok();
                        }));
                    }
                    menu.max_w(px(340.))
                })
        });
        card = card.child(h_flex().flex_wrap().gap(px(6.)).pt(px(10.)).border_t_1().border_color(color(theme::LINE_SOFT))
            .child(on_press(small_ghost(("gc-debate", id), Some(Lucide::RefreshCw), "再讨论一轮")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("每位成员读完其他人的回答，再答一轮").build(window, cx)),
                move |_, cx| again.update(cx, |session, cx| session.discuss_again(cx))))
            .child(continue_button)
            .children(legacy_reply)
            .when(!narrow, |row| row.child(div().flex_1()))
            .child(on_press(small_primary(("gc-execute", id), Some(Lucide::Play), "交给 Agent 执行…"), move |window, cx| {
                let session = execute_session.clone();
                execute_pane.update(cx, |pane, cx| pane.open_execute(&session, id, window, cx)).ok();
            }).test_support()));
    }
    card.into_any_element()
}

// ---------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------

struct MembersDialog {
    pane: WeakEntity<Pane>,
    session: Entity<Session>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl MembersDialog {
    fn new(pane: WeakEntity<Pane>, session: Entity<Session>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&session, |_, _, cx| cx.notify());
        MembersDialog { pane, session, focus: cx.focus_handle(), _observe: observe }
    }
}

impl Render for MembersDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.clone();
        let board = self.pane.update(cx, |pane, cx| pane.render_board(&session, true, window, cx)).unwrap_or_else(|_| div().into_any_element());
        v_flex().id("gs-dialog").track_focus(&self.focus).flex_1().min_h_0()
            .child(h_flex().flex_none().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(Lucide::Users).size(px(16.))).child("群聊成员"))
            .child(div().mt(px(14.)).child(board))
            .child(h_flex().flex_none().mt(px(18.)).gap(px(8.))
                .child(div().flex_1().text_size(px(12.)).line_height(relative(1.5)).text_color(color(theme::FAINT))
                    .child("改动从下一条消息开始生效；新成员会先读最新总结再回答。"))
                .child(on_press(primary_button("gs-done", "完成").role(Role::Button).aria_label("完成").tab_index(0)
                    .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT))),
                    |window, cx| window.close_dialog(cx)))
            )
    }
}

struct ExecuteDialog {
    source: Entity<Session>,
    summary: u64,
    projects: Vec<(String, PathBuf)>,
    project: Option<PathBuf>,
    targets: Vec<AgentKind>,
    target: Option<AgentKind>,
    note: Entity<TextareaState>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    opened: Instant,
    _input: Subscription,
}

impl ExecuteDialog {
    fn new(source: Entity<Session>, summary: u64, projects: Vec<(String, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let room = source.read(cx);
        let draft = room.group.as_ref().and_then(|group| group.summary_note(summary, &room.title())).unwrap_or_default();
        let host_agent = match room.group.as_ref().and_then(|group| group.entry(summary)) {
            Some(Entry::Summary { host, .. }) => host.kind(),
            _ => None,
        };
        let project = (!store::is_chat_dir(&room.cwd)).then(|| room.project().to_path_buf())
            .and_then(|project| projects.iter().find(|(_, cwd)| *cwd == project).map(|(_, cwd)| cwd.clone()));
        let host = cx.global::<AgentHost>();
        let targets: Vec<AgentKind> = AgentKind::BUILTIN.into_iter().filter(|agent| host.usable(*agent)).collect();
        let target = host_agent.filter(|agent| targets.contains(agent)).or_else(|| targets.first().copied());
        let note = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx);
            input.set_value(draft, window, cx);
            input
        });
        let subscription = cx.subscribe_in(&note, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } => this.confirm(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        ExecuteDialog { source, summary, projects, project, targets, target, note, scroll: ScrollHandle::new(), focus: cx.focus_handle(),
            opened: Instant::now(), _input: subscription }
    }

    fn host(&self, cx: &App) -> Option<Who> {
        match self.source.read(cx).group.as_ref().and_then(|group| group.entry(self.summary)) {
            Some(Entry::Summary { host, .. }) => Some(host.clone()),
            _ => None,
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(project), Some(agent)) = (self.project.clone(), self.target) else { return };
        let text = self.note.read(cx).value().trim().to_owned();
        if text.is_empty() { return; }
        let room = self.source.read(cx);
        let Some(room_id): Option<ConversationId> = room.conversation_id() else { return };
        let room_title = room.title().to_string();
        let title: String = format!("执行：{room_title}").chars().take(22).collect();
        let host = self.host(cx);
        let model = host.filter(|host| host.kind() == Some(agent))
            .and_then(|host| Group::models_for(agent, cx).into_iter().find(|model| model.provider == host.provider && model.id == host.model));
        let project_name = self.projects.iter().find(|(_, cwd)| *cwd == project).map_or_else(|| store::project_name(&project), |(name, _)| name.clone());
        let origin = GroupOrigin { room: room_id, title: room_title };
        let run_title = title.clone();
        let next = cx.new(|cx| {
            let mut next = Session::from_group_chat(project.clone(), agent, run_title, origin, None, None, cx);
            if let Some(model) = model { next.set_model(model, cx); }
            next
        });
        let note = format!("已交给 {} 在 {project_name} 执行，见侧栏「{title}」", agent.setup().name);
        self.source.update(cx, |session, cx| session.push_group_note(NoteIcon::Play, note, cx));
        window.close_dialog(cx);
        let toast = format!("已在 {project_name} 开始执行");
        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.start_from_group(next, Some(text), toast, Lucide::Play, window, cx));
    }
}

impl Render for ExecuteDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (scale, _) = pop(self.opened, window, cx);
        let px = |value: f32| gpui_kit::px(value * scale);
        let host = self.host(cx);
        let focus_border = color(theme::BORDER_HOVER);
        let chat = store::is_chat_dir(&self.source.read(cx).cwd);
        let projects = self.projects.iter().enumerate().map(|(index, (name, cwd))| {
            let on = self.project.as_ref() == Some(cwd);
            let cwd = cwd.clone();
            on_press(h_flex().id(("gx-project", index)).h(px(30.)).px(px(10.)).gap(px(6.)).rounded(px(8.)).border_1().cursor_pointer()
                .role(Role::Button).aria_selected(on).aria_label(name.clone()).tab_index(0)
                .text_size(px(13.)).text_color(color(if on { theme::TEXT } else { theme::TEXT_2 }))
                .bg(if on { color(theme::RAISED).blend(alpha(theme::ACCENT, 0.06)) } else { color(theme::RAISED) })
                .border_color(if on { alpha(theme::ACCENT, 0.6) } else { color(theme::LINE) })
                .when(!on, |chip| chip.hover(move |style| style.border_color(focus_border)))
                .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                .child(Icon::new(Lucide::Folder).size(px(14.))).child(name.clone()), {
                    let dialog = cx.entity().downgrade();
                    move |_, cx| { dialog.update(cx, |this, cx| { this.project = Some(cwd.clone()); cx.notify(); }).ok(); }
                })
        }).collect::<Vec<_>>();
        let agent_rows = self.targets.iter().map(|agent| {
            let agent = *agent;
            let selected = self.target == Some(agent);
            let runtime = cx.global::<AgentHost>().get(agent);
            let is_host = host.as_ref().is_some_and(|host| host.kind() == Some(agent));
            let model = if is_host { host.as_ref().map(|host| host.name.clone()) } else {
                runtime.default_model.as_ref().map(|model| if model.name.is_empty() { model.id.clone() } else { model.name.clone() })
            }.unwrap_or_else(|| "默认模型".into());
            let descriptor = agent.descriptor();
            let mode = descriptor.mode(descriptor.default_mode).map_or("默认", |entry| entry.label);
            let details = format!("{model} · {mode}{}", if is_host { " · 本群主持人" } else { "" });
            h_flex().id(("gx-agent", agent.index())).role(Role::RadioButton).aria_selected(selected).aria_label(agent.setup().name).tab_index(0)
                .w_full().px(px(12.)).py(px(10.)).gap(px(12.)).rounded(px(11.)).border_1().cursor_pointer()
                .bg(color(if selected { SELECTED_ROW } else { theme::DIALOG_FIELD }))
                .border_color(if selected { alpha(theme::ACCENT, 0.6) } else { color(theme::LINE) })
                .when(!selected, |row| row.hover(move |style| style.border_color(focus_border)))
                .focus_visible(|style| style.border_color(color(theme::TEXT_2)))
                .child(agents::mark(agent.setup(), 22.).size(px(22.)).rounded(px(6.)).text_size(px(12.)))
                .child(v_flex().flex_1().min_w_0().gap(px(2.))
                    .child(div().text_size(px(14.)).line_height(px(18.5)).child(agent.setup().name))
                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(color(theme::MUTED)).child(details)))
                .child(h_flex().size(px(16.)).flex_none().rounded_full().justify_center()
                    .when(selected, |radio| radio.bg(color(theme::ACCENT)).child(div().size(px(6.)).rounded_full().bg(color(SELECTED_ROW))))
                    .when(!selected, |radio| radio.border_1().border_color(color(RADIO_RING))))
                .on_click(cx.listener(move |this, _, _, cx| { this.target = Some(agent); cx.notify(); }))
                .on_key_down(cx.listener(move |this, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.keystroke.modifiers.platform {
                        cx.stop_propagation();
                        this.target = Some(agent);
                        cx.notify();
                    }
                }))
        }).collect::<Vec<_>>();
        let hint = match (&self.project, self.target) {
            (Some(project), Some(agent)) => {
                let name = self.projects.iter().find(|(_, cwd)| cwd == project).map_or_else(|| store::project_name(project), |(name, _)| name.clone());
                let descriptor = agent.descriptor();
                format!("新对话在 {name} 里按「{}」运行，可以在新对话里改。", descriptor.mode(descriptor.default_mode).map_or("默认", |entry| entry.label))
            }
            _ => "先选一个项目。".to_owned(),
        };
        let can = self.project.is_some() && self.target.is_some() && !self.note.read(cx).value().trim().is_empty();
        let label = |text: &'static str, aside: Option<&'static str>| h_flex().mb(px(6.)).gap(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED))
            .child(text).when_some(aside, |row, aside| row.child(div().text_color(color(theme::FAINT)).child(aside)));
        let body = v_flex().flex_none()
            .child(div().mt(px(8.)).text_size(px(13.)).line_height(relative(1.5)).text_color(color(theme::MUTED))
                .child("按这版总结开一个新的单聊，由一位 Agent 在项目里动手。群聊保持只读，不受影响。"))
            .child(v_flex().mt(px(16.)).child(label("在哪个项目", chat.then_some("这个群聊没有关联项目，选一个")))
                .child(h_flex().flex_wrap().gap(px(6.)).children(projects)
                    .when(self.projects.is_empty(), |row| row.child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child("还没有项目，先在侧栏打开一个项目。")))))
            .child(v_flex().mt(px(16.)).child(label("执行的 Agent", None)).child(v_flex().gap(px(6.)).children(agent_rows)))
            .child(v_flex().mt(px(16.)).child(label("执行说明", Some("按总结生成，可以改")))
                .child(div().id("gx-note-field")
                    .capture_action(|_: &gpui_kit::component::input::IndentInline, window, cx| { cx.stop_propagation(); window.focus_next(cx); })
                    .capture_action(|_: &gpui_kit::component::input::OutdentInline, window, cx| { cx.stop_propagation(); window.focus_prev(cx); })
                    .h(px(168.)).rounded(px(10.)).border_1()
                    .border_color(if self.note.focus_handle(cx).is_focused(window) { focus_border } else { color(theme::LINE) }).bg(color(theme::DIALOG_FIELD))
                    .child(Textarea::new(&self.note).aria_label("执行说明").h(relative(1.)).appearance(false)
                        .px(px(4.)).py(px(2.)).text_size(px(13.)).line_height(relative(1.6))))
                .child(div().mt(px(6.)).text_size(px(12.)).text_color(color(theme::FAINT)).child(hint)));
        v_flex().id("gx-dialog").track_focus(&self.focus).flex_1().min_h_0()
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control) {
                    cx.stop_propagation();
                    this.confirm(window, cx);
                }
            }))
            .child(h_flex().flex_none().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(Lucide::Play).size(px(16.))).child("交给 Agent 执行"))
            .child(div().id("gx-body").min_h_0().mx(px(-18.)).overflow_y_scroll().track_scroll(&self.scroll).child(body.px(px(18.))))
            .child(h_flex().flex_none().justify_end().mt(px(18.)).gap(px(8.))
                .child(Button::new("gx-cancel").ghost().h(px(32.)).px(px(14.)).rounded(px(9.)).label("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("gx-confirm").primary().h(px(32.)).px(px(14.)).rounded(px(9.)).disabled(!can)
                    .accessibility_label("开始执行")
                    .child(h_flex().gap(px(8.)).child("开始执行").child(div().text_size(px(11.)).opacity(0.65).child("⌘⏎")))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))))
    }
}
