//! Rendering one timeline row. Rows are produced lazily by the virtual list.
//!
//! Tool calls are drawn as one-line steps ("浏览了 / 编辑了 / 运行了") that
//! expand on click. Consecutive reads, and consecutive edits, share one step:
//! the first row of the run draws the whole group and the others draw nothing.

use std::time::Duration;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::shimmer::ShimmerText;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, FontWeight, HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use serde_json::Value;

use crate::session::{ApprovalOutcome, DialogAnswer, Item, ItemKind, Session, Tone, ToolCard, ToolState};
use crate::theme::{self, color};
use crate::widgets::{entrance, icon_button};
use crate::workspace::Workspace;

/// Widest the conversation column gets.
pub const COLUMN_WIDTH: f32 = 720.;
const ITEM_ENTRANCE: Duration = Duration::from_millis(320);
const TOGGLE_DURATION: Duration = Duration::from_millis(200);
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
        ItemKind::Tool(tool) if tool.approval.is_none() && tool.state != ToolState::AwaitingApproval => {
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

fn group_members(items: &[Item], head: usize, kind: StepKind) -> Vec<&ToolCard> {
    items[head..]
        .iter()
        .map_while(|item| match &item.kind {
            ItemKind::Tool(tool) if groupable(item) == Some(kind) => Some(tool),
            _ => None,
        })
        .collect()
}

fn arg(tool: &ToolCard, key: &str) -> String {
    tool.args.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

pub fn command_of(tool: &ToolCard) -> String {
    arg(tool, "command").lines().next().unwrap_or_default().to_string()
}

/// A short description of a running tool, for the sidebar and the changes card.
pub fn tool_activity(tool: &ToolCard) -> String {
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
            ItemKind::Tool(tool) if tool.state == ToolState::Done && step_kind(&tool.name) == StepKind::Edit => Some(edit_counts(tool)),
            _ => None,
        })
        .fold((0, 0), |(added, removed), (more_added, more_removed)| (added + more_added, removed + more_removed))
}

/// Lines added and removed by an `edit` or `write` call.
fn edit_counts(tool: &ToolCard) -> (usize, usize) {
    if tool.name == "write" {
        return (arg(tool, "content").lines().count(), 0);
    }
    let mut edits: Vec<&Value> = tool.args.get("edits").and_then(Value::as_array).map(|edits| edits.iter().collect()).unwrap_or_default();
    if tool.args.get("oldText").is_some() {
        edits.push(&tool.args);
    }
    edits.iter().fold((0, 0), |(added, removed), edit| {
        let text = |key: &str| edit.get(key).and_then(Value::as_str).unwrap_or_default().lines().count();
        (added + text("newText"), removed + text("oldText"))
    })
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 10. {
        format!("{seconds:.1}s")
    } else if seconds < 60. {
        format!("{seconds:.0}s")
    } else {
        format!("{}m {}s", duration.as_secs() / 60, duration.as_secs() % 60)
    }
}

fn format_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 { format!("{:.0} 秒", (ms as f64 / 1000.).max(1.)) } else { format!("{} 分 {} 秒", seconds / 60, seconds % 60) }
}

/// One row of the virtual list, padded into the conversation column.
pub fn render_row(session: &Entity<Session>, index: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let hidden = {
        let items = &session.read(cx).items;
        group_head(items, index).is_some_and(|head| head != index)
    };
    if hidden {
        return div().into_any_element();
    }
    let (is_last, born) = {
        let items = &session.read(cx).items;
        (index + 1 == items.len(), items.get(index).and_then(|item| item.born))
    };
    // New items fade in and rise 8px.
    let shown = entrance(born, ITEM_ENTRANCE, window);
    // Rows sit 16px apart, like the prototype's column gap. The last row adds the column's bottom padding.
    div()
        .relative()
        .top(px((1. - shown) * 8.))
        .opacity(shown)
        .w_full()
        .max_w(px(COLUMN_WIDTH))
        .mx_auto()
        .px(px(32.))
        .pb(px(if is_last { 20. } else { 16. }))
        .child(render_item(session, index, window, cx))
        .into_any_element()
}

fn render_item(session: &Entity<Session>, index: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let session_ref = session.read(cx);
    let Some(item) = session_ref.items.get(index) else {
        return div().into_any_element();
    };
    let id = item.id;
    let motion = entrance(item.toggled, TOGGLE_DURATION, window);
    let is_last = index + 1 == session_ref.items.len();
    let running = session_ref.is_running();
    match &item.kind {
        ItemKind::User(text) => user_message(id, text.clone()),
        ItemKind::Text(state) => div()
            .w_full()
            .text_size(px(14.5))
            .line_height(relative(1.75))
            .text_color(color(theme::TEXT))
            .child(TextView::new(state).selectable(true).style(prose_style()))
            .into_any_element(),
        ItemKind::Thinking { text, expanded } => thinking(session, id, text, *expanded, motion, is_last && running),
        ItemKind::Tool(tool) => {
            let kind = step_kind(&tool.name);
            let members = match kind {
                StepKind::Browse | StepKind::Edit if groupable(item).is_some() => group_members(&session_ref.items, index, kind),
                _ => vec![tool],
            };
            tool_row(session, id, tool, kind, &members, motion, cx)
        }
        ItemKind::Notice { text, tone } => notice(text.clone(), *tone),
        ItemKind::Dialog { request, answer, .. } => {
            dialog_line(request.title.clone().unwrap_or_default(), &request.method, answer.as_ref())
        }
    }
}

/// Inline code in agent replies reads as an accent chip, like the design's `code.inline`.
fn prose_style() -> TextViewStyle {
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

fn user_message(id: u64, text: SharedString) -> AnyElement {
    let copied = text.clone();
    h_flex()
        .id(("user-row", id))
        .group("user-row")
        .w_full()
        .justify_end()
        .items_center()
        .gap(px(6.))
        .child(
            div().invisible().group_hover("user-row", |style| style.visible()).child(
                icon_button(("copy-message", id), Lucide::Copy, 26.)
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()))),
            ),
        )
        .child(
            div()
                .max_w(relative(0.78))
                .px(px(16.))
                .py(px(10.))
                .rounded(px(18.))
                .bg(color(theme::USER_BG))
                .text_color(color(theme::USER_TEXT))
                .text_size(px(14.))
                .line_height(relative(1.6))
                .child(text),
        )
        .into_any_element()
}

fn step_head(id: impl Into<gpui_kit::ElementId>) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .w_full()
        .min_h(px(24.))
        .gap(px(9.))
        .text_size(px(14.))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|style| style.text_color(color(theme::TEXT_2)))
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

fn spinner() -> AnyElement {
    crate::widgets::spinner(13.)
}

fn tool_row(session: &Entity<Session>, id: u64, tool: &ToolCard, kind: StepKind, members: &[&ToolCard], motion: f32, cx: &App) -> AnyElement {
    let command = command_of(tool);
    let target = match kind {
        StepKind::Run => command.clone(),
        _ => tool_activity(tool),
    };
    match (&tool.approval, tool.state) {
        (_, ToolState::AwaitingApproval) => return waiting_line(Lucide::ShieldCheck, "等你批准", Some(target), "在下方处理", cx),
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
            if *always { "已允许，本对话内不再询问" } else { "已允许" }.into(),
            None,
            None,
            cx,
        )),
        _ => None,
    };
    let step = match kind {
        StepKind::Browse => browse_step(session, id, tool.expanded, motion, members, cx),
        StepKind::Edit => edit_step(session, id, tool.expanded, motion, members, cx),
        StepKind::Run => run_step(session, id, tool, motion, cx),
        StepKind::Other => other_step(session, id, tool, motion, cx),
    };
    match approval_line {
        Some(line) => v_flex().w_full().gap(px(16.)).child(line).child(step).into_any_element(),
        None => step,
    }
}

fn any_running(members: &[&ToolCard]) -> bool {
    members.iter().any(|tool| matches!(tool.state, ToolState::Pending | ToolState::Running))
}

fn toggle(session: &Entity<Session>, id: u64) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
    let session = session.clone();
    move |_, _, cx| session.update(cx, |session, cx| session.toggle_expanded(id, cx))
}

fn browse_step(session: &Entity<Session>, id: u64, open: bool, motion: f32, members: &[&ToolCard], cx: &App) -> AnyElement {
    let running = any_running(members);
    let all_reads = members.iter().all(|tool| tool.name == "read");
    let title = match (running, all_reads) {
        (true, _) => "正在浏览".to_string(),
        (false, true) => format!("浏览了 {} 个文件", members.len()),
        (false, false) => format!("浏览了 {} 处", members.len()),
    };
    let chip_text = |tool: &ToolCard| match tool.name.as_str() {
        "read" => file_name(&arg(tool, "path")),
        "grep" | "find" => arg(tool, "pattern"),
        _ => file_name(&arg(tool, "path")),
    };
    let chips: Vec<AnyElement> = members
        .iter()
        .take(3)
        .map(|tool| {
            div()
                .flex_none()
                .px(px(7.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(color(theme::RAISED))
                .text_color(color(theme::TEXT_2))
                .text_size(px(12.))
                .child(chip_text(tool))
                .into_any_element()
        })
        .collect();
    let head = step_head(("step", id))
        .child(icon(Lucide::Eye).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child(title))
        .child(h_flex().min_w_0().overflow_hidden().gap(px(6.)).font_family(mono(cx)).children(chips))
        .when(running, |this| this.child(spinner()))
        .child(chevron(open, motion))
        .on_click(toggle(session, id));
    let body = open.then(|| {
        step_body(
            members
                .iter()
                .enumerate()
                .map(|(line, tool)| file_line(SharedString::from(format!("read-file-{id}-{line}")), Lucide::File, tool_activity(tool), None, cx).into_any_element())
                .collect(),
        )
    });
    v_flex().w_full().child(head).children(body.map(|body| div().opacity(motion).child(body))).into_any_element()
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

fn edit_step(session: &Entity<Session>, id: u64, open: bool, motion: f32, members: &[&ToolCard], cx: &App) -> AnyElement {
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
    let failed = members.iter().any(|tool| tool.state == ToolState::Failed);
    let title = if running { "正在编辑".to_string() } else { format!("编辑了 {} 个文件", files.len()) };
    let head = step_head(("step", id))
        .child(icon(Lucide::Pencil).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child(title))
        .when(running, |this| {
            this.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono(cx))
                    .text_size(px(13.))
                    .text_color(color(theme::TEXT_2))
                    .child(files.last().map(|file| file.0.clone()).unwrap_or_default()),
            )
            .child(spinner())
        })
        .when(!running, |this| this.child(line_counts_inline(added, removed, cx)))
        .when(failed, |this| this.child(div().flex_none().text_size(px(12.5)).text_color(color(theme::RED)).child("有失败")))
        .child(chevron(open, motion))
        .on_click(toggle(session, id));
    let body = open.then(|| {
        step_body(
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
    v_flex().w_full().child(head).children(body.map(|body| div().opacity(motion).child(body))).into_any_element()
}

fn step_meta(tool: &ToolCard) -> Option<AnyElement> {
    match tool.state {
        ToolState::Pending | ToolState::Running => Some(spinner()),
        ToolState::Stopped => Some(div().flex_none().text_size(px(12.5)).text_color(color(theme::FAINT)).child("已停止").into_any_element()),
        ToolState::Failed => Some(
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
        ToolState::Done => tool.duration_ms.map(|ms| {
            div().flex_none().text_size(px(12.5)).text_color(color(theme::GREEN)).child(format!("✓ {}", format_ms(ms))).into_any_element()
        }),
        ToolState::AwaitingApproval | ToolState::Denied => None,
    }
}

fn run_step(session: &Entity<Session>, id: u64, tool: &ToolCard, motion: f32, cx: &App) -> AnyElement {
    let running = matches!(tool.state, ToolState::Pending | ToolState::Running);
    let open = tool.expanded || running;
    let head = step_head(("step", id))
        .child(icon(Lucide::SquareTerminal).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child(if running { "正在运行" } else { "运行了" }))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(mono(cx))
                .text_size(px(13.))
                .text_color(color(theme::TEXT_2))
                .child(command_of(tool)),
        )
        .children(step_meta(tool))
        .child(chevron(open, motion))
        .on_click(toggle(session, id));
    let body = (open && !tool.output.trim().is_empty()).then(|| {
        let lines: Vec<&str> = tool.output.lines().collect();
        let skip = lines.len().saturating_sub(OUTPUT_LINES);
        step_body(vec![
            v_flex()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .children(lines.into_iter().skip(skip).map(|line| div().whitespace_nowrap().child(line.to_string())))
                .into_any_element(),
        ])
    });
    v_flex().w_full().child(head).children(body.map(|body| div().opacity(motion).child(body))).into_any_element()
}

fn other_step(session: &Entity<Session>, id: u64, tool: &ToolCard, motion: f32, cx: &App) -> AnyElement {
    let running = matches!(tool.state, ToolState::Pending | ToolState::Running);
    let head = step_head(("step", id))
        .child(icon(Lucide::Wrench).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child(if running { "正在调用" } else { "调用了" }))
        .child(div().min_w_0().font_family(mono(cx)).text_size(px(13.)).text_color(color(theme::TEXT_2)).child(tool.name.clone()))
        .children(step_meta(tool))
        .child(chevron(tool.expanded, motion))
        .on_click(toggle(session, id));
    let body = (tool.expanded && !tool.output.trim().is_empty()).then(|| {
        step_body(vec![
            div()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .child(tool.output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n"))
                .into_any_element(),
        ])
    });
    v_flex().w_full().child(head).children(body.map(|body| div().opacity(motion).child(body))).into_any_element()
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

fn dialog_glyph(method: &str) -> Lucide {
    match method {
        "input" => Lucide::TextAlignStart,
        "editor" => Lucide::Pencil,
        _ => Lucide::CircleQuestionMark,
    }
}

fn dialog_line(title: String, method: &str, answer: Option<&DialogAnswer>) -> AnyElement {
    let glyph = dialog_glyph(method);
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
        Some(DialogAnswer::Answered(text)) => base
            .text_color(color(theme::MUTED))
            .child(icon(Lucide::CircleCheck).size(px(16.)).text_color(color(theme::GREEN)))
            .child(div().flex_none().child(title))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(color(theme::TEXT_2)).child(text.clone()))
            .into_any_element(),
        Some(other) => {
            let why = match other {
                DialogAnswer::Skipped => "你跳过了",
                DialogAnswer::TimedOut if method == "confirm" => "超时，按「否」继续",
                DialogAnswer::TimedOut => "超时，自动跳过",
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

fn thinking(session: &Entity<Session>, id: u64, text: &str, expanded: bool, motion: f32, streaming: bool) -> AnyElement {
    if streaming {
        return h_flex()
            .h(px(22.))
            .gap(px(9.))
            .text_size(px(14.))
            .text_color(color(theme::FAINT))
            .child(icon(Lucide::Sparkle).size(px(14.)))
            .child(ShimmerText::new("正在思考").id(("thinking-shimmer", id)).highlight_color(color(theme::TEXT)))
            .into_any_element();
    }
    let head = step_head(("thinking", id))
        .child(icon(Lucide::Sparkle).size(px(16.)).text_color(color(theme::FAINT)))
        .child(div().flex_none().child("思考过程"))
        .child(chevron(expanded, motion))
        .on_click(toggle(session, id));
    let body = expanded.then(|| {
        step_body(vec![
            div()
                .text_size(px(13.))
                .line_height(relative(1.7))
                .text_color(color(theme::MUTED))
                .child(text.to_string())
                .into_any_element(),
        ])
    });
    v_flex().w_full().child(head).children(body.map(|body| div().opacity(motion).child(body))).into_any_element()
}

fn notice(text: SharedString, tone: Tone) -> AnyElement {
    if tone != Tone::Info {
        let (glyph, tint) = match tone {
            Tone::Warning => (Lucide::TriangleAlert, color(theme::ACCENT_TEXT)),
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
