//! Rendering one timeline row. Rows are produced lazily by the virtual list.
//!
//! Tool calls are drawn as one-line steps ("浏览了 / 编辑了 / 运行了") that
//! expand on click. Consecutive reads, and consecutive edits, share one step:
//! the first row of the run draws the whole group and the others draw nothing.

use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName as Lucide;
use crate::running_feedback::{running_label, running_line, running_mark};
use gpui_kit::component::input::{Escape as InputEscape, Textarea};
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, ClipboardItem, ContentMask, Element, ElementId, Entity, FocusHandle, Focusable as _,
    FontWeight, GlobalElementId, HighlightStyle, Hsla, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Style, Styled as _, TestSupportExt as _,
    Window, div, px, relative, size,
};
use serde_json::Value;

use agent_core::{ApprovalOutcome, ItemKind, Level, QuestionAnswer, QuestionKind, Todo, TodoStatus, Tool, ToolStatus};

use crate::session::{Item, Session};
use crate::agents::{self, AgentKind};
use crate::theme::{self, color};
use crate::widgets::{entrance, icon_button};
use crate::workspace::Workspace;

/// Widest the conversation column gets.
const ITEM_ENTRANCE: Duration = Duration::from_millis(320);
const TOGGLE_DURATION: Duration = Duration::from_millis(200);
pub(crate) const HANDOFF_EXPAND: Duration = Duration::from_millis(260);
const LINE_FADE: Duration = Duration::from_millis(200);
/// Lines of command output kept on screen.
const OUTPUT_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Browse,
    Edit,
    Run,
    Other,
}

pub fn step_kind(tool_name: &str) -> StepKind {
    match tool_name {
        "read" | "grep" | "find" | "ls" => StepKind::Browse,
        "edit" | "write" => StepKind::Edit,
        "bash" => StepKind::Run,
        _ => StepKind::Other,
    }
}

fn groupable(item: &Item) -> Option<StepKind> {
    match &item.kind {
        ItemKind::Tool(tool) if tool.approval.is_none() && tool.status != ToolStatus::AwaitingApproval => {
            Some(step_kind(&tool.name)).filter(|kind| matches!(kind, StepKind::Browse | StepKind::Edit))
        }
        _ => None,
    }
}

/// The first row of the read or edit run that `index` belongs to.
pub fn group_head(items: &[Item], index: usize) -> Option<usize> {
    let kind = groupable(items.get(index)?)?;
    let mut head = index;
    while head > 0 && groupable(&items[head - 1]) == Some(kind) {
        head -= 1;
    }
    Some(head)
}

fn group_members(items: &[Item], head: usize, kind: StepKind) -> Vec<&Tool> {
    items[head..]
        .iter()
        .map_while(|item| match &item.kind {
            ItemKind::Tool(tool) if groupable(item) == Some(kind) => Some(tool),
            _ => None,
        })
        .collect()
}

fn arg(tool: &Tool, key: &str) -> String {
    tool.input.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

pub fn command_of(tool: &Tool) -> String {
    arg(tool, "command").lines().next().unwrap_or_default().to_string()
}

/// A short description of a running tool, for the sidebar and the changes card.
pub fn tool_activity(tool: &Tool) -> String {
    match tool.name.as_str() {
        "bash" => format!("$ {}", command_of(tool)),
        "edit" | "write" => format!("编辑 {}", arg(tool, "path")),
        "read" => format!("读取 {}", arg(tool, "path")),
        "grep" | "find" => format!("搜索 {}", arg(tool, "pattern")),
        "ls" => format!("列出 {}", arg(tool, "path")),
        name => format!("调用 {name}"),
    }
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Lines added and removed by every finished edit in a conversation, for its sidebar row.
pub fn line_counts(items: &[Item]) -> (usize, usize) {
    items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.status == ToolStatus::Done && step_kind(&tool.name) == StepKind::Edit => Some(edit_counts(tool)),
            _ => None,
        })
        .fold((0, 0), |(added, removed), (more_added, more_removed)| (added + more_added, removed + more_removed))
}

/// Lines added and removed by an `edit` or `write` call.
fn edit_counts(tool: &Tool) -> (usize, usize) {
    if tool.name == "write" {
        return (arg(tool, "content").lines().count(), 0);
    }
    let mut edits: Vec<&Value> = tool.input.get("edits").and_then(Value::as_array).map(|edits| edits.iter().collect()).unwrap_or_default();
    if tool.input.get("oldText").is_some() {
        edits.push(&tool.input);
    }
    edits.iter().fold((0, 0), |(added, removed), edit| {
        let text = |key: &str| edit.get(key).and_then(Value::as_str).unwrap_or_default().lines().count();
        (added + text("newText"), removed + text("oldText"))
    })
}

fn format_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 { format!("{:.0} 秒", (ms as f64 / 1000.).max(1.)) } else { format!("{} 分 {} 秒", seconds / 60, seconds % 60) }
}

const LAST_ROW_PADDING: f32 = 20.;

pub(crate) fn compaction_progress_row() -> AnyElement {
    div().w_full().pb(px(LAST_ROW_PADDING))
        .child(notice("正在压缩上下文…".into(), Level::Info)).into_any_element()
}

/// One row of the virtual list.
pub fn render_row(session: &Entity<Session>, index: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let (hidden, fork_note, note_first) = {
        let conversation = session.read(cx);
        let hidden = group_head(&conversation.items, index).is_some_and(|head| head != index);
        let fork_note = conversation.fork_origin().filter(|_| conversation.fork_note_row() == Some(index))
            .map(|origin| if origin.from_message { format!("从「{}」分叉，原对话保持不变", origin.title) }
                else { format!("复制自「{}」，之后两边互不影响", origin.title) });
        (hidden, fork_note, conversation.fork_origin().is_some_and(|origin| origin.inherited_turns == 0))
    };
    if hidden && fork_note.is_none() {
        return div().into_any_element();
    }
    let (is_last, born, starts_turn, leaving) = {
        let state = session.read(cx);
        let item = state.items.get(index);
        let leaving = state.message_edit.as_ref().and_then(|edit| {
            (index >= state.index_of(edit.row)?).then_some(edit.leaving).flatten()
        });
        let replacing_progress = item.is_some_and(|item| matches!(&item.kind, ItemKind::Notice { text, .. }
            if text.starts_with("已压缩上下文 ") || text.starts_with("已自动压缩上下文 ")
                || text.starts_with("压缩没有完成：")));
        // Compaction feedback updates in place, instead of entering as a new message.
        let born = item.filter(|_| !replacing_progress).and_then(|item| item.born);
        (index + 1 == state.items.len() && !state.gate && !state.context_progress(), born,
            index > 0 && item.is_some_and(|item| matches!(item.kind, ItemKind::User { .. })), leaving)
    };
    let highlight = session.read(cx).search_hit.filter(|(id, _)| session.read(cx).items.get(index).is_some_and(|item| item.id == *id))
        .map_or(0., |(_, since)| 1. - entrance(Some(since), Duration::from_millis(1600), window, cx));
    // New items fade in and rise 8px.
    let shown = entrance(born, ITEM_ENTRANCE, window, cx);
    let leaving = leaving.map_or(0., |since| entrance(Some(since), Duration::from_millis(180), window, cx));
    let note = fork_note.map(|text| h_flex().gap(px(8.)).text_size(px(12.5)).text_color(color(theme::FAINT))
        .child(Icon::new(Lucide::GitFork).size(px(16.))).child(text));
    let mut row = div()
        .relative()
        .top(px((1. - shown) * 8. + leaving * 6.))
        .opacity(shown * (1. - leaving))
        .w_full()
        .when(starts_turn, |row| row.pt(px(14.)))
        .when(highlight > 0., |row| row.rounded(px(12.)).bg(theme::alpha(theme::ACCENT, highlight * 0.13)))
        .pb(px(if is_last { LAST_ROW_PADDING } else { 10. }));
    let note = if note_first {
        if let Some(note) = note { row = row.child(note.mb(px(if hidden { 0. } else { 10. }))); }
        None
    } else { note };
    row.when(!hidden, |row| row.child(render_item(session, index, window, cx)))
        .when_some(note, |row, note| row.child(note.mt(px(if hidden { 0. } else { 10. }))))
        .into_any_element()
}

fn render_item(session: &Entity<Session>, index: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let session_ref = session.read(cx);
    let Some(item) = session_ref.items.get(index) else {
        return div().into_any_element();
    };
    let id = item.id;
    if let Some((title, detail, handled)) = session_ref.failure_at(id) {
        let hint = if session_ref.automation_id().is_some() {
            "不会自动重试。改好任务说明或项目后，可以在「自动化」里手动运行。"
        } else { "对话记录仍在。可以在下方编辑草稿，再决定是否重新发送。" };
        let session = session.clone();
        return v_flex().id(("agent-failure", id)).test_support().p(px(14.)).gap(px(8.)).rounded(px(12.))
            .border_1().border_color(color(theme::LINE_SOFT)).bg(color(theme::RAISED))
            .child(h_flex().gap(px(8.)).text_size(px(14.)).child(Icon::new(Lucide::X).size(px(14.))).child(title))
            .child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child(detail.to_owned()))
            .child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child(hint))
            .when(handled, |body| body.child(div().text_size(px(12.)).text_color(color(theme::MUTED)).child("已处理")))
            .when(!handled, |body| body.child(h_flex().child(crate::widgets::plain_button("handle-agent-failure", "标为已处理")
                .test_support()
                .role(Role::Button).tab_index(0).focus_visible(|style| style.bg(color(theme::MENU_HOVER)))
                .on_click(move |_, _, cx| session.update(cx, |state, cx| state.handle_failure(id, cx))))))
            .into_any_element();
    }
    let motion = entrance(item.toggled, TOGGLE_DURATION, window, cx);
    let fold = Fold::new(item.expanded, item.toggled, cx.reduce_motion());
    let is_last = index + 1 == session_ref.items.len();
    let running = session_ref.is_running();
    if let Some((number, handoff)) = session_ref.handoff_at(id) {
        return handoff_row(session, item, number, handoff, window, cx);
    }
    match &item.kind {
        ItemKind::User { text } => user_message(id, text.clone().into(), item.attachments.clone(),
            session, session_ref.has_forkable_row(id), window, cx),
        ItemKind::Assistant { text, streaming } => match &item.markdown {
            Some(state) => div()
                .relative()
                .w_full()
                .text_size(px(14.5))
                .line_height(relative(1.75))
                .text_color(color(theme::TEXT))
                .child(TextView::new(state).selectable(true).style(prose_style()))
                .when(*streaming && running, |body| body.child(stream_caret(state.clone(), text.clone(), item.born)))
                .into_any_element(),
            None => div().into_any_element(),
        },
        ItemKind::Reasoning { text, .. } => thinking(session, id, text, item.expanded, fold, is_last && running),
        ItemKind::Tool(tool) => {
            let kind = step_kind(&tool.name);
            let members = match kind {
                StepKind::Browse | StepKind::Edit if groupable(item).is_some() => group_members(&session_ref.items, index, kind),
                _ => vec![tool],
            };
            tool_row(session, id, tool, (item.expanded, item.fresh_lines), kind, &members, fold, window, cx)
        }
        ItemKind::Notice { text, level } => notice(text.clone().into(), *level),
        ItemKind::Question(question) => dialog_line(question.title.clone(), question.kind, question.answer.as_ref()),
        ItemKind::Todos(todos) => plan_summary(session, item, todos, motion, session_ref.plan_stopped(id)),
    }
}

fn stream_caret(state: Entity<TextViewState>, text: String, born: Option<Instant>) -> impl IntoElement {
    gpui_kit::canvas(move |bounds, window, cx| {
        if !cx.reduce_motion() {
            window.request_animation_frame();
            if born.is_some_and(|time| time.elapsed().as_millis() % 900 >= 450) { return None; }
        }
        let view = state.read(cx);
        let list = view.list_state();
        let last = list.item_count().checked_sub(1).and_then(|index| list.bounds_for_item(index)).unwrap_or(bounds);
        let last_paragraph = text.trim_end().rsplit("\n\n").next().unwrap_or_default();
        let last_line = last_paragraph.rsplit('\n').next().unwrap_or_default();
        let text = SharedString::from(last_line.trim_start_matches(['#', '>', ' ']).replace(['*', '`'], ""));
        let style = window.text_style();
        let run = style.to_run(text.len());
        let width = last.size.width.min(bounds.size.width).max(px(8.));
        let advance = window.text_system().shape_text(text.clone(), px(14.5), &[run], Some(width), None).ok()
            .and_then(|lines| lines.last().and_then(|line| line.position_for_index(text.len(), px(25.375))))
            .map_or(px(0.), |point| point.x);
        let x = (last.left() + advance + px(2.)).min(bounds.right() - px(7.));
        let y = (last.bottom() - px(20.)).clamp(bounds.top(), (bounds.bottom() - px(15.)).max(bounds.top()));
        Some(Bounds::new(gpui_kit::point(x, y), size(px(7.), px(15.))))
    }, |_, caret, window, _| {
        if let Some(bounds) = caret {
            window.paint_quad(gpui_kit::quad(bounds, px(1.), color(theme::ACCENT), px(0.),
                gpui_kit::transparent_black(), gpui_kit::BorderStyle::Solid));
        }
    }).absolute().top_0().left_0().size_full()
}

fn handoff_row(session: &Entity<Session>, item: &Item, number: usize, handoff: &agent_core::Handoff, window: &Window, cx: &App) -> AnyElement {
    let id = item.id;
    let who = |key: &str| {
        let agent = AgentKind::from_id(key);
        h_flex().gap(px(6.)).flex_none().text_color(color(theme::TEXT_2))
            .children(agent.map(|agent| agents::mark(agent.setup(), 16.)))
            .child(agent.map_or(key, |agent| agent.descriptor().label).to_owned())
    };
    let dash = || div().flex_1().h(px(1.)).border_t_1().border_dashed().border_color(color(theme::LINE));
    let at = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(handoff.at)).unwrap_or(SystemTime::UNIX_EPOCH);
    let age = crate::workspace::relative_time(at);
    let progress = |duration: Duration, curve| {
        let time = item.toggled.map_or(1., |toggled| toggled.elapsed().as_secs_f32() / duration.as_secs_f32());
        let progress = ease(time.clamp(0., 1.), curve);
        if item.expanded { progress } else { 1. - progress }
    };
    let reduced = if item.expanded { 1. } else { 0. };
    let height = if cx.reduce_motion() { reduced } else { progress(HANDOFF_EXPAND, [0.2, 0.8, 0.2, 1.]) };
    let fade = if cx.reduce_motion() { reduced } else { progress(TOGGLE_DURATION, [0.25, 0.1, 0.25, 1.]) };
    let turned = if cx.reduce_motion() { reduced } else { progress(TOGGLE_DURATION, [0.2, 0.8, 0.2, 1.]) };
    let fields = Rc::new(handoff.note.lines().filter_map(|line| {
        let (label, value) = line.split_once('：').unwrap_or(("", line));
        (!value.trim().is_empty()).then(|| (label.to_owned(), SharedString::from(value.trim().to_owned())))
    }).collect::<Vec<_>>());
    let text_style = window.text_style();
    let label_width = fields.iter().filter(|(label, _)| !label.is_empty()).map(|(label, _)| {
        window.text_system().layout_line(label.clone(), px(13.), &[text_style.to_run(label.len())], None).width
    }).fold(px(0.), |width, label| width.max(label)).min(px(140.));
    let row_scope = format!("handoff-{}-{id}", session.entity_id().as_u64());
    v_flex().py(px(6.)).gap(px(10.))
        .child(h_flex().gap(px(8.)).text_size(px(12.5)).text_color(color(theme::FAINT)).whitespace_nowrap()
            .child(dash().mr(px(4.)))
            .child(who(&handoff.from))
            .child(Icon::new(Lucide::ChevronRight).size(px(11.)))
            .child(who(&handoff.to))
            .child(div().child(format!("· 第 {} 段 · {age}", number + 1)))
            .child(dash().ml(px(4.))))
        .child(v_flex().px(px(12.)).border_1().border_color(color(theme::Tone::new(0x242427, 0xdcdce2)))
            .rounded(px(12.)).bg(color(theme::Tone::new(0x1a1a1c, 0xffffff)))
            .child(h_flex().id(("handoff-note", id)).gap(px(8.)).h(px(38.))
                .role(Role::Button).tab_index(0).aria_label("交接说明").aria_expanded(item.expanded)
                .cursor_pointer().focus_visible(|style| style.bg(color(theme::HOVER))).on_click(toggle(session, id))
                .child(Icon::new(Lucide::FileText).size(px(14.)).text_color(color(theme::FAINT)))
                .child(div().flex_1().text_size(px(13.)).text_color(color(theme::TEXT_2)).child("交接说明"))
                .child(div().font_family(mono(cx)).text_size(px(11.5)).text_color(color(theme::FAINT))
                    .child(format!("handoffs/{number}.md")))
                .child(chevron(true, turned)))
            .when(height > 0., |card| {
                let rows = fields.clone();
                let body = Rc::new(move || {
                    v_flex().pl(px(24.)).pt(px(2.)).pb(px(12.)).gap(px(5.))
                        .text_size(px(13.)).line_height(px(21.)).text_color(color(theme::TEXT_2))
                        .children(rows.iter().enumerate().map(|(index, (label, value))| h_flex().items_start().gap(px(12.))
                            .child(div().w(label_width).flex_none().text_color(color(theme::FAINT)).child(label.clone()))
                            .child(div().min_w_0().flex_1().when(height >= 1., |value_box| value_box.child(
                                gpui_kit::base::SelectableText::new(format!("{row_scope}-{index}"), value.clone())))
                                .when(height < 1., |value_box| value_box.child(value.clone()))))).into_any_element()
                });
                if height >= 1. {
                    card.child(body())
                } else {
                    let fields = fields.clone();
                    card.child(div().opacity(fade).child(AnimatedHeight {
                        body: body(), progress: height,
                        measure: Rc::new(move |width, window, style| {
                            let wrap = (width - px(36.) - label_width).max(px(1.));
                            let lines: usize = fields.iter().map(|(label, value)| {
                                wrapped_rows(window, style, value, px(13.), wrap).max(if label.is_empty() {
                                    0
                                } else { wrapped_rows(window, style, &label.clone().into(), px(13.), label_width) })
                            }).sum();
                            px(14. + lines as f32 * 21. + fields.len().saturating_sub(1) as f32 * 5.)
                        }),
                    }))
                }
            }))
        .into_any_element()
}

type HeightMeasure = Rc<dyn Fn(Pixels, &Window, &gpui_kit::TextStyle) -> Pixels>;

struct AnimatedHeight {
    body: AnyElement,
    measure: HeightMeasure,
    progress: f32,
}

impl Element for AnimatedHeight {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        window: &mut Window, _: &mut App) -> (LayoutId, ()) {
        let measure = self.measure.clone();
        let progress = self.progress;
        let style = window.text_style();
        (window.request_measured_layout(Style::default(), move |known, avail, window, _| {
            let width = known.width.unwrap_or_else(|| match avail.width {
                AvailableSpace::Definite(width) => width,
                _ => px(500.),
            });
            size(width, measure(width, window, &style) * progress)
        }), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.body.prepaint_as_root(bounds.origin, size(AvailableSpace::Definite(bounds.size.width), AvailableSpace::MaxContent), window, cx);
        });
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| self.body.paint(window, cx));
    }
}

fn wrapped_rows(window: &Window, style: &gpui_kit::TextStyle, text: &SharedString, font: Pixels, width: Pixels) -> usize {
    let run = style.to_run(text.len());
    window.text_system().shape_text(text.clone(), font, &[run], Some(width.max(px(1.))), None)
        .map_or(1, |lines| lines.iter().map(|line| 1 + line.wrap_boundaries.len()).sum::<usize>().max(1))
}

#[derive(Clone, Copy)]
struct Fold { height: f32, alpha: f32, angle: f32 }

impl Fold {
    const OPEN: Self = Self { height: 1., alpha: 1., angle: 1. };

    fn new(open: bool, changed: Option<Instant>, reduced: bool) -> Self {
        let amount = |duration: Duration, curve| {
            let t = changed.filter(|_| !reduced).map_or(1., |time| (time.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.));
            let amount = ease(t, curve);
            if open { amount } else { 1. - amount }
        };
        Self { height: amount(HANDOFF_EXPAND, [0.2, 0.8, 0.2, 1.]),
            alpha: amount(TOGGLE_DURATION, [0.25, 0.1, 0.25, 1.]),
            angle: amount(TOGGLE_DURATION, [0.2, 0.8, 0.2, 1.]) }
    }

    fn body(self, body: AnyElement, measure: HeightMeasure) -> AnyElement {
        if self.height == 1. { body }
        else { div().opacity(self.alpha).child(AnimatedHeight { body, measure, progress: self.height }).into_any_element() }
    }

    fn files(self, entries: Vec<AnyElement>) -> AnyElement {
        let count = entries.len();
        self.body(step_body(vec![v_flex().gap(px(2.)).children(entries).into_any_element()]),
            Rc::new(move |_, _, _| px(14. + 26. * count as f32 + 2. * count.saturating_sub(1) as f32)))
    }

    fn text(self, body: AnyElement, text: SharedString, font_size: f32, line_height: f32, family: Option<SharedString>) -> AnyElement {
        self.body(body, Rc::new(move |width, window, style| {
            let mut style = style.clone();
            if let Some(family) = &family { style.font_family = family.clone(); }
            let rows = wrapped_rows(window, &style, &text, px(font_size), width - px(25.));
            px(14. + line_height * rows as f32)
        }))
    }
}

pub(crate) fn ease(t: f32, [x1, y1, x2, y2]: [f32; 4]) -> f32 {
    if t <= 0. || t >= 1. { return t; }
    let bezier = |u: f32, a, b| 3. * (1. - u).powi(2) * u * a + 3. * (1. - u) * u.powi(2) * b + u.powi(3);
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..12 {
        let u = (lo + hi) * 0.5;
        if bezier(u, x1, x2) < t { lo = u; } else { hi = u; }
    }
    bezier((lo + hi) * 0.5, y1, y2)
}

pub fn todo_list(todos: &[Todo], changed: &[usize], motion: f32) -> gpui_kit::Div {
    v_flex().children(todos.iter().enumerate().map(|(index, todo)| {
        let (mark, tint) = match todo.status {
            TodoStatus::Done => (Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::GREEN)).into_any_element(), theme::FAINT),
            TodoStatus::InProgress => (running_mark(11.), theme::TEXT),
            TodoStatus::Pending => (div().size(px(11.)).rounded_full().border_1().border_color(color(theme::FAINT)).into_any_element(), theme::TEXT_2),
        };
        h_flex().items_start().gap(px(9.)).py(px(3.)).text_size(px(13.)).line_height(px(18.))
            .child(h_flex().w(px(14.)).h(px(18.)).flex_none().justify_center()
                .opacity(if changed.contains(&index) { motion } else { 1. }).child(mark))
            .child(div().min_w_0().text_color(color(tint)).child(todo.text.clone()))
    }))
}

fn plan_summary(session: &Entity<Session>, item: &Item, todos: &[Todo], motion: f32, stopped: bool) -> AnyElement {
    let count = todos.iter().filter(|todo| todo.status == TodoStatus::Done).count();
    let all = count == todos.len();
    let label = format!("计划 {count}/{}", todos.len());
    let tail = if all { "全部完成" } else if stopped { "已停止" } else { "未完成" };
    let target = session.clone();
    let id = item.id;
    let height = if item.expanded { motion } else { 1. - motion };
    v_flex().child(h_flex().id(("plan-summary", id)).role(Role::Button).tab_index(0)
        .aria_label(format!("{label} · {tail}，{}", if item.expanded { "收起" } else { "展开" }))
        .min_h(px(24.)).gap(px(9.)).rounded(px(6.)).text_size(px(14.)).text_color(color(theme::MUTED))
        .cursor_pointer().hover(|row| row.text_color(color(theme::TEXT_2)))
        .focus_visible(|row| row.bg(color(theme::HOVER)))
        .on_click(toggle(session, id))
        .on_key_down(move |event, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                target.update(cx, |session, cx| session.toggle_expanded(id, cx));
                cx.stop_propagation();
            }
        })
        .child(icon(Lucide::FileText).size(px(14.)).text_color(color(theme::FAINT)))
        .child(label)
        .child(div().text_size(px(12.5)).text_color(color(if all { theme::GREEN } else { theme::FAINT })).child(format!("· {tail}")))
        .child(icon(if item.expanded { Lucide::ChevronDown } else { Lucide::ChevronRight }).size(px(13.)).text_color(color(theme::FAINT))))
        .when(height > 0., |row| row.child(div().max_h(px(height * (todos.len() as f32 * 24. + 14.))).overflow_hidden().opacity(height)
            .child(div().ml(px(7.)).mt(px(8.)).mb(px(2.)).pl(px(16.)).py(px(2.)).border_l_2()
                .border_color(color(theme::LINE)).child(todo_list(todos, &[], 1.)))))
        .into_any_element()
}

/// Inline code in agent replies reads as an accent chip, like the design's `code.inline`.
pub(crate) fn prose_style() -> TextViewStyle {
    TextViewStyle::default().inline_code(HighlightStyle {
        color: Some(color(theme::ACCENT_TEXT)),
        background_color: Some(color(theme::RAISED)),
        ..HighlightStyle::default()
    })
}

fn icon(name: Lucide) -> Icon {
    Icon::new(name)
}

fn mono(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

pub(crate) fn user_message(id: u64, text: SharedString, files: Vec<crate::attachments::Attachment>, source: &Entity<Session>,
    fork: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    struct Tools { from: f32, over: bool, changed: Option<Instant> }
    impl Tools {
        fn opacity(&self) -> (f32, bool) {
            let t = self.changed.map_or(1., |start| (start.elapsed().as_secs_f32() / 0.15).min(1.));
            (self.from + ((if self.over { 1. } else { 0. }) - self.from) * ease(t, [0.25, 0.1, 0.25, 1.]), t < 1.)
        }
    }
    let state = window.use_keyed_state(format!("message-tools-{}-{id}", source.entity_id().as_u64()), cx,
        |_, _| Tools { from: 0., over: false, changed: None });
    let (opacity, animating) = state.read(cx).opacity();
    let opacity = if cx.reduce_motion() { if state.read(cx).over { 1. } else { 0. } } else {
        if animating { window.request_animation_frame(); }
        opacity
    };
    let keyboard = |button: gpui_kit::Stateful<gpui_kit::Div>, label| button.role(Role::Button).tab_index(0)
        .aria_label(label).focus_visible(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)));
    let fork_source = source.clone();
    let session = source.read(cx);
    let text: SharedString = crate::group::display_text(&text).to_owned().into();
    let text = if session.agent == crate::agents::AgentKind::Pi {
        agent_pi::display_skill_prompt(&text).map_or(text, SharedString::from)
    } else {
        text
    };
    let copied = text.clone();
    let message = crate::message_refs::body(&text, &session.cwd, &[], false,
        crate::slash::commands(session, cx), cx.theme().mono_font_family.clone());
    let tiles = files.iter().enumerate().map(|(index, file)| {
        let preview = files.clone();
        crate::attachments::tile(file, index, true, false, None,
            move |origin, window, cx| crate::attachments::preview(preview.clone(), index, origin, window, cx),
            None::<fn(&mut Window, &mut App)>, window, cx)
    }).collect::<Vec<_>>();
    let focus = window.use_keyed_state(format!("message-focus-{}-{id}", source.entity_id().as_u64()), cx, |_, cx| cx.focus_handle());
    let focus: FocusHandle = focus.read(cx).clone();
    let session = source.read(cx);
    let group = session.group.is_some();
    if let Some(edit) = session.message_edit.as_ref().filter(|edit| edit.row == id) {
        return message_editor(source, edit, tiles, window, cx);
    }
    let can_edit = session.can_edit_message(id, cx);
    let timestamp = session.index_of(id).and_then(|index| session.items[index].sent_at).and_then(message_time);
    let edit_source = source.clone();
    let edit_focus = focus.clone();
    let controls = h_flex().id(("message-actions", id)).relative().gap(px(2.)).opacity(opacity)
        .when(group, |bar| bar.left(px((1. - opacity) * 4.)))
        .when(!group && !cx.reduce_motion(), |bar| bar.top(px((opacity - 1.) * 3.)))
        .in_focus(|style| style.opacity(1.).left(px(0.)).top(px(0.)))
        .when_some(timestamp.filter(|_| !group), |bar, (short, full)| bar.child(
            div().id(("message-time", id)).mr(px(6.)).text_size(px(12.)).text_color(color(theme::FAINT))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx))
                .child(short),
        ))
        .child(keyboard(icon_button(("copy-message", id), Lucide::Copy, if group { 26. } else { 24. }), "复制")
            .test_support()
            .when(!group, |button| button.text_color(color(theme::FAINT)))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("复制").build(window, cx))
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()))))
        .when(can_edit, |bar| bar.child(keyboard(icon_button(("edit-message", id), Lucide::Pencil, 24.), "编辑")
            .test_support().text_color(color(theme::FAINT))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("编辑").build(window, cx))
            .on_click(move |_, window, cx| edit_source.update(cx, |session, cx| session.start_message_edit(id, edit_focus.clone(), window, cx)))))
        .when(fork, |bar| bar.child(keyboard(icon_button(("fork-message", id), Lucide::GitFork, 24.), "从这里分叉")
            .test_support().text_color(color(theme::FAINT))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("从这里分叉，原对话保持不变").build(window, cx))
            .on_click(move |_, window, cx| {
                let source = fork_source.clone();
                Workspace::with_global(window, cx, move |workspace, window, cx| workspace.fork_at(source, id, window, cx));
            })));
    let body = v_flex().min_w_0().max_w(relative(0.78)).items_end().gap(px(6.))
        .when(!tiles.is_empty(), |body| body.child(h_flex().min_w_0().flex_wrap().justify_end().gap(px(6.)).children(tiles)))
        .when(!text.is_empty(), |body| body.child(div().px(px(16.)).py(px(10.)).rounded(px(18.))
            .bg(color(theme::USER_BG)).text_color(color(theme::USER_TEXT)).text_size(px(14.)).line_height(relative(1.6)).child(message)));
    let row = div().id(("user-row", id)).test_support()
        .on_hover(move |over, _, cx| state.update(cx, |state, cx| {
            if state.over != *over {
                state.from = state.opacity().0;
                state.over = *over;
                state.changed = Some(Instant::now());
                cx.notify();
            }
        }))
        .flex().w_full();
    if group {
        row.justify_end().items_center().gap(px(6.)).child(controls).child(body).into_any_element()
    } else {
        row.flex_col().items_end().child(body)
            .child(controls.track_focus(&focus).h(px(24.)).mt(px(2.)).mb(px(-8.))).into_any_element()
    }
}

fn message_time(at: u64) -> Option<(String, String)> {
    use chrono::Datelike as _;
    let sent = chrono::DateTime::from_timestamp_millis(i64::try_from(at).ok()?)?.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    let clock = sent.format("%H:%M");
    let short = match (today - sent.date_naive()).num_days() {
        0 => clock.to_string(),
        1 => format!("昨天 {clock}"),
        _ if today.year() == sent.year() => sent.format("%-m月%-d日 %H:%M").to_string(),
        _ => sent.format("%Y年%-m月%-d日").to_string(),
    };
    Some((short, sent.format("%Y年%-m月%-d日 %H:%M").to_string()))
}

fn message_editor(source: &Entity<Session>, edit: &crate::session::MessageEdit, tiles: Vec<AnyElement>, window: &mut Window, cx: &App) -> AnyElement {
    let state = source.read(cx);
    let later = state.index_of(edit.row).map_or(0, |index| state.items[index + 1..].iter()
        .filter(|item| matches!(item.kind, ItemKind::User { .. })).count());
    let hint = if later > 0 { format!("发送后从这条重新开始，后面 {later} 轮会被替换；已改动的文件不会撤回") }
        else { "发送后重新回答这一条；已改动的文件不会撤回".to_owned() };
    let send_enabled = state.can_edit_message(edit.row, cx) && !edit.input.read(cx).value().trim().is_empty();
    let shown = if cx.reduce_motion() { 1. } else { entrance(Some(edit.shown), Duration::from_millis(200), window, cx) };
    let cancel = source.clone();
    let escape = source.clone();
    let send = source.clone();
    let focused = edit.input.read(cx).focus_handle(cx).is_focused(window);
    let button = |button: gpui_kit::Stateful<gpui_kit::Div>| button.h(px(30.)).px(px(13.))
        .focus_visible(|style| style.border_color(color(theme::ACCENT)));
    v_flex().id(("message-editor", edit.row)).test_support()
        .w_full().rounded(px(18.)).pl(px(16.)).pr(px(12.)).pt(px(12.)).pb(px(10.))
        .bg(color(theme::RAISED)).border_1().border_color(color(if focused { theme::BORDER_HOVER } else { theme::LINE }))
        .opacity(shown)
        .capture_action(move |_: &InputEscape, window, cx| {
            cx.stop_propagation();
            escape.update(cx, |session, cx| session.cancel_message_edit(window, cx));
        })
        .when(!tiles.is_empty(), |editor| editor.child(h_flex().flex_wrap().gap(px(6.)).mb(px(8.)).children(tiles)))
        .child(Textarea::new(&edit.input).appearance(false).aria_label("消息内容").disabled(edit.pending)
            .text_size(px(14.5)).line_height(relative(1.6)))
        .child(h_flex().mt(px(10.)).gap(px(6.)).child(div().flex_1().min_w_0().text_size(px(12.))
            .line_height(relative(1.5)).text_color(color(theme::FAINT)).child(hint))
            .child(button(crate::widgets::plain_button("cancel-message-edit", "取消")).test_support()
                .when(!edit.pending, |button| button.role(Role::Button).tab_index(0)
                    .on_click(move |_, window, cx| cancel.update(cx, |session, cx| session.cancel_message_edit(window, cx)))))
            .child(button(crate::widgets::primary_button("send-message-edit", "发送")).test_support()
                .when(send_enabled, |button| button.role(Role::Button).tab_index(0)
                    .on_click(move |_, window, cx| send.update(cx, |session, cx| session.send_message_edit(window, cx))))
                .when(!send_enabled, |button| button.opacity(0.45))))
        .into_any_element()
}

fn step_head(id: impl Into<gpui_kit::ElementId>) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button).tab_index(0)
        .w_full()
        .min_h(px(24.))
        .gap(px(9.))
        .text_size(px(14.))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|style| style.text_color(color(theme::TEXT_2)))
        .focus_visible(|style| style.text_color(color(theme::TEXT)).bg(color(theme::HOVER)))
}

/// A right chevron that turns down as its step opens. `motion` is how far the last toggle has come, 0 to 1.
fn chevron(open: bool, motion: f32) -> Icon {
    let turned = if open { motion } else { 1. - motion };
    icon(Lucide::ChevronRight).size(px(14.)).text_color(color(theme::FAINT)).rotate(gpui_kit::radians(turned * std::f32::consts::FRAC_PI_2))
}

pub fn line_counts_inline(added: usize, removed: usize, cx: &App) -> AnyElement {
    h_flex()
        .flex_none()
        .gap(px(6.))
        .font_family(mono(cx))
        .text_size(px(12.))
        .when(added > 0, |this| this.child(div().text_color(color(theme::GREEN)).child(format!("+{added}"))))
        .when(removed > 0, |this| this.child(div().text_color(color(theme::RED)).child(format!("-{removed}"))))
        .into_any_element()
}

/// Indented body under an expanded step.
fn step_body(children: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .mt(px(8.))
        .mb(px(2.))
        .ml(px(7.))
        .pl(px(16.))
        .py(px(2.))
        .border_l_2()
        .border_color(color(theme::LINE))
        .children(children)
        .into_any_element()
}

fn tool_row(
    session: &Entity<Session>,
    id: u64,
    tool: &Tool,
    (expanded, fresh_lines): (bool, Option<(usize, Instant)>),
    kind: StepKind,
    members: &[&Tool],
    fold: Fold,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let command = command_of(tool);
    let target = match kind {
        StepKind::Run => command.clone(),
        _ => tool_activity(tool),
    };
    match (&tool.approval, tool.status) {
        (_, ToolStatus::AwaitingApproval) => return waiting_line(Lucide::ShieldCheck, "等你批准", Some(target), "在下方处理", cx),
        (Some(ApprovalOutcome::Denied { reason }), _) => {
            return resolved_line(Lucide::ShieldX, color(theme::RED), "已拒绝".into(), Some(target), Some(reason.clone()), cx);
        }
        (Some(ApprovalOutcome::Cancelled), _) => {
            return resolved_line(Lucide::ShieldCheck, color(theme::FAINT), "审批已取消".into(), Some(target), None, cx);
        }
        _ => {}
    }
    let approval_line = match &tool.approval {
        Some(ApprovalOutcome::Allowed { edited: Some(_), .. }) => {
            Some(resolved_line(Lucide::ShieldCheck, color(theme::GREEN), "已允许你修改后的命令".into(), Some(target), None, cx))
        }
        Some(ApprovalOutcome::Allowed { always, .. }) => Some(resolved_line(
            Lucide::ShieldCheck,
            color(theme::GREEN),
            if *always && tool.approval_prompt.is_some() { "已允许，本对话内允许同类请求" }
            else if *always { "已允许，本对话内不再询问" } else { "已允许" }.into(),
            None,
            None,
            cx,
        )),
        _ => None,
    };
    let step = match kind {
        StepKind::Browse => browse_step(session, id, expanded, fold, members, cx),
        StepKind::Edit => edit_step(session, id, expanded, fold, members, cx),
        StepKind::Run => run_step(session, id, tool, (expanded, fresh_lines), fold, window, cx),
        StepKind::Other => other_step(session, id, tool, expanded, fold, cx),
    };
    match approval_line {
        Some(line) => v_flex().w_full().gap(px(10.)).child(line).child(step).into_any_element(),
        None => step,
    }
}

fn step_tint(lit: bool, base: theme::Tone) -> gpui_kit::Hsla {
    color(if lit { theme::TEXT } else { base })
}

fn step_contents(lit: bool) -> gpui_kit::Div {
    h_flex().gap(px(9.)).min_w_0().when(lit, |row| row.text_color(color(theme::TEXT)))
}

fn tool_header(
    id: u64, running: bool, open: bool, session: &Entity<Session>,
    contents: impl Fn(bool) -> AnyElement + 'static,
) -> AnyElement {
    let contents = if running { running_line(("tool-sweep", id), contents) } else { contents(false) };
    step_head(("step", id)).aria_expanded(open).on_click(toggle(session, id)).child(contents).into_any_element()
}

fn any_running(members: &[&Tool]) -> bool {
    members.iter().any(|tool| tool.status == ToolStatus::Running)
}

fn toggle(session: &Entity<Session>, id: u64) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
    let session = session.clone();
    move |_, _, cx| session.update(cx, |session, cx| session.toggle_expanded(id, cx))
}

fn browse_step(session: &Entity<Session>, id: u64, open: bool, fold: Fold, members: &[&Tool], cx: &App) -> AnyElement {
    let running = any_running(members);
    let all_reads = members.iter().all(|tool| tool.name == "read");
    let title = match (running, all_reads) {
        (true, _) => "正在浏览".to_string(),
        (false, true) => format!("浏览了 {} 个文件", members.len()),
        (false, false) => format!("浏览了 {} 处", members.len()),
    };
    let chip_text = |tool: &Tool| match tool.name.as_str() {
        "read" => file_name(&arg(tool, "path")),
        "grep" | "find" => arg(tool, "pattern"),
        _ => file_name(&arg(tool, "path")),
    };
    let chips: Vec<String> = members.iter().take(3).map(|tool| chip_text(tool)).collect();
    let font = mono(cx);
    let head = tool_header(id, running, open, session, move |lit| {
        step_contents(lit)
            .child(icon(Lucide::Eye).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().flex_none().child(title.clone()))
            .child(h_flex().min_w_0().overflow_hidden().gap(px(6.)).font_family(font.clone()).children(chips.iter().cloned().map(|text| {
                div().flex_none().px(px(7.)).py(px(1.)).rounded(px(5.)).bg(color(theme::RAISED))
                    .text_color(step_tint(lit, theme::TEXT_2)).text_size(px(12.)).child(text)
            })))
            .child(chevron(true, fold.angle).text_color(step_tint(lit, theme::FAINT)))
            .into_any_element()
    });
    let body = (fold.height > 0.).then(|| {
        fold.files(
            members
                .iter()
                .enumerate()
                .map(|(line, tool)| file_line(SharedString::from(format!("read-file-{id}-{line}")), Lucide::File, tool_activity(tool), None, cx).into_any_element())
                .collect(),
        )
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn file_line(
    id: impl Into<gpui_kit::ElementId>,
    glyph: Lucide,
    text: String,
    counts: Option<(usize, usize)>,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .h(px(26.))
        .ml(px(-4.))
        .pl(px(4.))
        .pr(px(8.))
        .gap(px(8.))
        .rounded(px(6.))
        .font_family(mono(cx))
        .text_size(px(12.5))
        .text_color(color(theme::TEXT_2))
        .hover(|style| style.bg(color(theme::HOVER)))
        .child(icon(glyph).size(px(14.)).text_color(color(theme::FAINT)))
        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text))
        .when_some(counts, |this, (added, removed)| this.child(line_counts_inline(added, removed, cx)))
}

fn edit_step(session: &Entity<Session>, id: u64, open: bool, fold: Fold, members: &[&Tool], cx: &App) -> AnyElement {
    let running = any_running(members);
    // One line per file, in first-edited order.
    let mut files: Vec<(String, usize, usize)> = Vec::new();
    for tool in members {
        let path = arg(tool, "path");
        let (added, removed) = edit_counts(tool);
        match files.iter_mut().find(|(existing, _, _)| *existing == path) {
            Some(file) => {
                file.1 += added;
                file.2 += removed;
            }
            None => files.push((path, added, removed)),
        }
    }
    let added: usize = files.iter().map(|file| file.1).sum();
    let removed: usize = files.iter().map(|file| file.2).sum();
    let failed = members.iter().any(|tool| tool.status == ToolStatus::Failed);
    let title = if running { "正在编辑".to_string() } else { format!("编辑了 {} 个文件", files.len()) };
    let last_file = files.last().map(|file| file.0.clone()).unwrap_or_default();
    let font = mono(cx);
    let counts = (!running).then(|| line_counts_inline(added, removed, cx).into_any_element());
    let content = move |lit| step_contents(lit)
        .child(icon(Lucide::Pencil).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
        .child(div().flex_none().child(title.clone()))
        .when(running, |this| this.child(
            div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(font.clone())
                .text_size(px(13.)).text_color(step_tint(lit, theme::TEXT_2)).child(last_file.clone())
        ));
    let failure = move |lit| div().flex_none().text_size(px(12.5))
        .text_color(step_tint(lit, theme::RED)).child("有失败");
    let head = if running {
        tool_header(id, true, open, session, move |lit| content(lit)
            .when(failed, |row| row.child(failure(lit)))
            .child(chevron(true, fold.angle).text_color(step_tint(lit, theme::FAINT))).into_any_element())
    } else {
        step_head(("step", id)).aria_expanded(open).on_click(toggle(session, id))
            .child(content(false).children(counts).when(failed, |row| row.child(failure(false)))
                .child(chevron(true, fold.angle)))
            .into_any_element()
    };
    let body = (fold.height > 0.).then(|| {
        fold.files(
            files
                .iter()
                .enumerate()
                .map(|(line, (path, added, removed))| {
                    let target = path.clone();
                    file_line(SharedString::from(format!("edit-file-{id}-{line}")), Lucide::File, path.clone(), Some((*added, *removed)), cx)
                        .cursor_pointer()
                        .on_click(move |_, window, cx| {
                            let target = target.clone();
                            Workspace::with_global(window, cx, move |workspace, _, cx| workspace.jump_to_file(&target, cx));
                        })
                        .into_any_element()
                })
                .collect(),
        )
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn step_meta(tool: &Tool) -> Option<AnyElement> {
    match tool.status {
        ToolStatus::Pending | ToolStatus::Running => None,
        ToolStatus::Stopped => Some(div().flex_none().text_size(px(12.5)).text_color(color(theme::FAINT)).child("已停止").into_any_element()),
        ToolStatus::Failed => Some(
            div()
                .flex_none()
                .text_size(px(12.5))
                .text_color(color(theme::RED))
                .child(match tool.duration_ms {
                    Some(ms) => format!("✕ {}", format_ms(ms)),
                    None => "✕ 失败".to_string(),
                })
                .into_any_element(),
        ),
        ToolStatus::Done => tool.duration_ms.map(|ms| {
            div().flex_none().text_size(px(12.5)).text_color(color(theme::GREEN)).child(format!("✓ {}", format_ms(ms))).into_any_element()
        }),
        ToolStatus::AwaitingApproval | ToolStatus::Denied => None,
    }
}

fn run_step(
    session: &Entity<Session>,
    id: u64,
    tool: &Tool,
    (expanded, fresh_lines): (bool, Option<(usize, Instant)>),
    fold: Fold,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let running = tool.status == ToolStatus::Running;
    let open = expanded || running;
    let fold = if running { Fold::OPEN } else { fold };
    let command = command_of(tool);
    let font = mono(cx);
    let label = if running { "正在运行" } else if tool.status == ToolStatus::Pending { "等待运行" } else { "运行了" };
    let contents = move |lit| step_contents(lit)
        .child(icon(Lucide::SquareTerminal).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
        .child(div().flex_none().child(label))
        .child(
            div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                .font_family(font.clone()).text_size(px(13.))
                .text_color(step_tint(lit, theme::TEXT_2)).child(command.clone()),
        );
    let head = if running {
        tool_header(id, true, open, session, move |lit| contents(lit)
            .child(chevron(true, fold.angle).text_color(step_tint(lit, theme::FAINT))).into_any_element())
    } else {
        step_head(("step", id)).aria_expanded(open).on_click(toggle(session, id))
            .child(contents(false).children(step_meta(tool)).child(chevron(true, fold.angle)))
            .into_any_element()
    };
    let body = (fold.height > 0. && !tool.output.trim().is_empty()).then(|| {
        let lines: Vec<&str> = tool.output.lines().collect();
        let skip = lines.len().saturating_sub(OUTPUT_LINES);
        // Lines from the latest live update fade in.
        let (fresh_count, fresh_started) = fresh_lines.map_or((0, None), |(count, started)| (count, Some(started)));
        let fresh_opacity = entrance(fresh_started, LINE_FADE, window, cx);
        let first_fresh = lines.len().saturating_sub(fresh_count);
        let contents = lines.iter().skip(skip).copied().collect::<Vec<_>>().join("\n");
        let body = step_body(vec![
            v_flex()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .children(lines.into_iter().enumerate().skip(skip).map(|(number, line)| {
                    div()
                        .when(number >= first_fresh, |this| this.opacity(fresh_opacity))
                        .child(if line.is_empty() { "\u{00a0}".to_string() } else { line.to_string() })
                }))
                .into_any_element(),
        ]);
        fold.text(body, contents.into(), 12.5, 12.5 * 1.75, Some(mono(cx)))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn other_step(session: &Entity<Session>, id: u64, tool: &Tool, expanded: bool, fold: Fold, cx: &App) -> AnyElement {
    let running = tool.status == ToolStatus::Running;
    let name = tool.name.clone();
    let font = mono(cx);
    let label = if running { "正在调用" } else if tool.status == ToolStatus::Pending { "等待调用" } else { "调用了" };
    let contents = move |lit| step_contents(lit)
        .child(icon(Lucide::Wrench).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
        .child(div().flex_none().child(label))
        .child(div().min_w_0().font_family(font.clone()).text_size(px(13.)).text_color(step_tint(lit, theme::TEXT_2)).child(name.clone()));
    let head = if running {
        tool_header(id, true, expanded, session, move |lit| contents(lit)
            .child(chevron(true, fold.angle).text_color(step_tint(lit, theme::FAINT))).into_any_element())
    } else {
        step_head(("step", id)).aria_expanded(expanded).on_click(toggle(session, id))
            .child(contents(false).children(step_meta(tool)).child(chevron(true, fold.angle)))
            .into_any_element()
    };
    let body = (fold.height > 0. && !tool.output.trim().is_empty()).then(|| {
        let contents: SharedString = tool.output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n").into();
        let body = step_body(vec![
            div()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .child(contents.clone())
                .into_any_element(),
        ]);
        fold.text(body, contents, 12.5, 12.5 * 1.75, Some(mono(cx)))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

/// "等你批准 cmd ……… 在下方处理": the controls live in the panel under the thread.
fn waiting_line(glyph: Lucide, label: &str, target: Option<String>, hint: &'static str, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(9.))
        .text_size(px(14.))
        .text_color(color(theme::ACCENT_TEXT))
        .child(icon(glyph).size(px(16.)))
        .child(div().flex_none().child(label.to_string()))
        .when_some(target, |this, target| {
            this.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono(cx))
                    .text_size(px(13.))
                    .text_color(color(theme::TEXT_2))
                    .child(target),
            )
        })
        .child(div().flex_1())
        .child(
            h_flex()
                .flex_none()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(color(theme::FAINT))
                .child(hint)
                .child(icon(Lucide::ChevronDown).size(px(12.))),
        )
        .into_any_element()
}

fn resolved_line(glyph: Lucide, tint: Hsla, label: SharedString, target: Option<String>, note: Option<String>, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(9.))
        .text_size(px(14.))
        .text_color(color(theme::MUTED))
        .child(icon(glyph).size(px(16.)).text_color(tint))
        .child(div().flex_none().child(label))
        .when_some(target, |this, target| {
            this.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono(cx))
                    .text_size(px(13.))
                    .text_color(color(theme::TEXT_2))
                    .child(target),
            )
        })
        .when_some(note.filter(|note| !note.is_empty()), |this, note| {
            this.child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(color(theme::FAINT)).child(format!("· {note}")))
        })
        .into_any_element()
}

pub fn dialog_glyph(kind: QuestionKind) -> Lucide {
    match kind {
        QuestionKind::Input => Lucide::TextAlignStart,
        QuestionKind::Editor => Lucide::Pencil,
        QuestionKind::Select | QuestionKind::Confirm => Lucide::CircleQuestionMark,
    }
}

/// What the timeline says the user answered, or None when they did not.
fn answer_text(kind: QuestionKind, answer: &QuestionAnswer) -> Option<String> {
    match answer {
        QuestionAnswer::Chosen(option) => Some(option.clone()),
        QuestionAnswer::Confirmed(yes) => Some(if *yes { "是" } else { "否" }.to_string()),
        QuestionAnswer::Entered(_) if kind == QuestionKind::Editor => Some("已确认内容".to_string()),
        QuestionAnswer::Entered(text) => Some(text.clone()),
        QuestionAnswer::Skipped | QuestionAnswer::Cancelled | QuestionAnswer::TimedOut => None,
    }
}

fn dialog_line(title: String, kind: QuestionKind, answer: Option<&QuestionAnswer>) -> AnyElement {
    let glyph = dialog_glyph(kind);
    let base = h_flex().w_full().gap(px(9.)).text_size(px(14.));
    match answer {
        None => base
            .text_color(color(theme::ACCENT_TEXT))
            .child(icon(glyph).size(px(16.)))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .text_size(px(12.))
                    .text_color(color(theme::FAINT))
                    .child("在下方回答")
                    .child(icon(Lucide::ChevronDown).size(px(12.))),
            )
            .into_any_element(),
        Some(answer) if let Some(text) = answer_text(kind, answer) => base
            .text_color(color(theme::MUTED))
            .child(icon(Lucide::CircleCheck).size(px(16.)).text_color(color(theme::GREEN)))
            .child(div().flex_none().child(title))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(color(theme::TEXT_2)).child(text))
            .into_any_element(),
        Some(other) => {
            let why = match other {
                QuestionAnswer::Skipped => "你跳过了",
                QuestionAnswer::TimedOut if kind == QuestionKind::Confirm => "超时，按「否」继续",
                QuestionAnswer::TimedOut => "超时，自动跳过",
                _ => "已取消",
            };
            base.text_color(color(theme::MUTED))
                .child(icon(glyph).size(px(16.)).text_color(color(theme::FAINT)))
                .child(div().flex_none().child(title))
                .child(div().text_color(color(theme::FAINT)).child(format!("· {why}")))
                .into_any_element()
        }
    }
}

fn thinking(session: &Entity<Session>, id: u64, text: &str, expanded: bool, fold: Fold, streaming: bool) -> AnyElement {
    if streaming {
        return h_flex()
            .h(px(22.))
            .gap(px(9.))
            .text_size(px(14.))
            .text_color(color(theme::FAINT))
            .child(icon(Lucide::Sparkle).size(px(14.)))
            .child(running_label(("thinking-shimmer", id), "正在思考"))
            .into_any_element();
    }
    let head = step_head(("thinking", id))
        .child(icon(Lucide::Sparkle).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child("思考过程"))
        .aria_expanded(expanded).child(chevron(true, fold.angle))
        .on_click(toggle(session, id));
    let body = (fold.height > 0.).then(|| {
        let body = step_body(vec![
            div()
                .text_size(px(13.))
                .line_height(relative(1.7))
                .text_color(color(theme::MUTED))
                .child(text.to_string())
                .into_any_element(),
        ]);
        fold.text(body, text.to_owned().into(), 13., 13. * 1.7, None)
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn notice(text: SharedString, level: Level) -> AnyElement {
    let failed = level == Level::Warning && text.starts_with("压缩没有完成：");
    if failed || (level == Level::Info && agent_core::text::is_context_feedback(text.as_ref())) {
        let progress = text.starts_with("正在压缩上下文");
        let glyph = if failed { Lucide::TriangleAlert } else if text.contains("压缩上下文") { Lucide::ChevronsDownUp } else { Lucide::Sparkle };
        let tint = if failed { theme::ORANGE } else { theme::MUTED };
        let dash = || div().flex_1().min_w(px(8.)).h(px(1.)).border_t_1().border_dashed().border_color(color(theme::LINE));
        let label = if progress {
            running_label("compaction-in-progress", text)
        } else {
            div().min_w_0().child(text).into_any_element()
        };
        return h_flex().gap(px(8.)).min_h(px(20.)).line_height(px(20.)).text_color(color(tint)).text_size(px(14.))
            .child(dash().mr(px(4.))).child(icon(glyph).size(px(14.)))
            .child(label).child(dash().ml(px(4.))).into_any_element();
    }
    if level != Level::Info {
        let (glyph, tint) = match level {
            Level::Warning => (Lucide::TriangleAlert, color(theme::ACCENT_TEXT)),
            _ => (Lucide::CircleAlert, color(theme::RED)),
        };
        return h_flex()
            .w_full()
            .gap(px(8.))
            .items_start()
            .text_size(px(13.))
            .text_color(tint)
            .child(icon(glyph).size(px(15.)).mt(px(2.)))
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element();
    }
    let dash = || div().flex_1().h(px(1.)).border_t_1().border_dashed().border_color(color(theme::LINE));
    h_flex()
        .w_full()
        .gap(px(12.))
        .text_size(px(12.5))
        .text_color(color(theme::FAINT))
        .child(dash())
        .child(div().flex_none().font_weight(FontWeight::NORMAL).child(text))
        .child(dash())
        .into_any_element()
}
