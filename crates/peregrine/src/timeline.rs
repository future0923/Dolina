//! Rendering one timeline row. Rows are produced lazily by the virtual list.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use pi_rpc::UiAnswer;
use serde_json::Value;

use crate::session::{ApprovalChoice, ItemKind, Session, Tone, ToolCard, ToolState};
use crate::theme::{self, color};

/// Lines of tool output shown while a card is collapsed.
const PREVIEW_LINES: usize = 12;
/// Lines shown for an expanded card.
const EXPANDED_LINES: usize = 400;

pub fn render_item(session: &Entity<Session>, index: usize, _window: &mut Window, cx: &mut App) -> AnyElement {
    let session_ref = session.read(cx);
    let Some(item) = session_ref.items.get(index) else {
        return div().into_any_element();
    };
    let id = item.id;
    match &item.kind {
        ItemKind::User(text) => user_message(text.clone(), cx),
        ItemKind::Text(state) => div()
            .w_full()
            .text_size(px(14.))
            .line_height(relative(1.6))
            .child(TextView::new(state).selectable(true))
            .into_any_element(),
        ItemKind::Thinking { text, expanded } => thinking(session, id, text, *expanded, cx),
        ItemKind::Tool(tool) => tool_card(session, id, tool, cx),
        ItemKind::Notice { text, tone } => notice(text.clone(), *tone, cx),
        ItemKind::Dialog { request, answered } => {
            dialog(session, id, request.title.clone(), request.message.clone(), &request.method, &request.options, answered.clone(), cx)
        }
    }
}

fn icon(name: Lucide) -> Icon {
    Icon::new(name)
}

fn user_message(text: SharedString, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .justify_end()
        .child(
            div()
                .max_w(relative(0.82))
                .px_4()
                .py_3()
                .rounded(px(12.))
                .bg(color(theme::SUBTLE))
                .border_1()
                .border_color(cx.theme().border)
                .text_size(px(14.))
                .line_height(relative(1.6))
                .child(text),
        )
        .into_any_element()
}

fn thinking(session: &Entity<Session>, id: u64, text: &str, expanded: bool, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let session = session.clone();
    v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .id(("thinking", id))
                .gap_2()
                .text_size(px(13.))
                .text_color(muted)
                .cursor_pointer()
                .child(icon(Lucide::Brain).size_4())
                .child("思考过程")
                .child(icon(if expanded { Lucide::ChevronDown } else { Lucide::ChevronRight }).size_3p5())
                .on_click(move |_, _, cx| session.update(cx, |session, cx| session.toggle_expanded(id, cx))),
        )
        .when(expanded, |this| {
            this.child(
                div()
                    .pl_3()
                    .border_l_2()
                    .border_color(cx.theme().border)
                    .text_size(px(13.))
                    .line_height(relative(1.6))
                    .text_color(muted)
                    .child(text.to_string()),
            )
        })
        .into_any_element()
}

fn notice(text: SharedString, tone: Tone, cx: &App) -> AnyElement {
    let (glyph, tint) = match tone {
        Tone::Info => (Lucide::Info, cx.theme().muted_foreground),
        Tone::Warning => (Lucide::TriangleAlert, color(theme::ACCENT)),
        Tone::Error => (Lucide::CircleAlert, color(theme::REMOVED)),
    };
    h_flex()
        .w_full()
        .gap_2()
        .items_start()
        .text_size(px(13.))
        .text_color(tint)
        .child(icon(glyph).size_4().mt(px(2.)))
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

struct ToolSummary {
    glyph: Lucide,
    verb: String,
    detail: String,
    approval_title: &'static str,
}

fn summarize(tool: &ToolCard) -> ToolSummary {
    let arg = |key: &str| tool.args.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    // "正在运行" while running, "已运行" once finished, plain "运行" while waiting or cut short.
    let verb = |base: &str| match tool.state {
        ToolState::Pending | ToolState::Running => format!("正在{base}"),
        ToolState::Done | ToolState::Failed => format!("已{base}"),
        ToolState::AwaitingApproval | ToolState::Denied | ToolState::Stopped => base.to_string(),
    };
    match tool.name.as_str() {
        "bash" => ToolSummary {
            glyph: Lucide::Terminal,
            verb: verb("运行"),
            detail: arg("command").lines().next().unwrap_or_default().to_string(),
            approval_title: "需要你批准这条命令",
        },
        "edit" => ToolSummary {
            glyph: Lucide::Pencil,
            verb: verb("编辑"),
            detail: arg("path"),
            approval_title: "需要你批准这个改动",
        },
        "write" => ToolSummary {
            glyph: Lucide::FilePlus,
            verb: verb("写入"),
            detail: arg("path"),
            approval_title: "需要你批准写入这个文件",
        },
        "read" => ToolSummary { glyph: Lucide::Eye, verb: verb("读取"), detail: arg("path"), approval_title: "需要你批准读取" },
        "grep" | "find" => ToolSummary {
            glyph: Lucide::Search,
            verb: verb("搜索"),
            detail: [arg("pattern"), arg("path")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  "),
            approval_title: "需要你批准搜索",
        },
        "ls" => ToolSummary { glyph: Lucide::FolderOpen, verb: verb("列出"), detail: arg("path"), approval_title: "需要你批准列出目录" },
        name => ToolSummary {
            glyph: Lucide::Wrench,
            verb: verb("调用"),
            detail: name.to_string(),
            approval_title: "需要你批准这次工具调用",
        },
    }
}

/// Removed and added lines described by an `edit` call's arguments.
fn edit_lines(args: &Value) -> Vec<(bool, String)> {
    let mut edits: Vec<&Value> = args.get("edits").and_then(Value::as_array).map(|edits| edits.iter().collect()).unwrap_or_default();
    if args.get("oldText").is_some() {
        edits.push(args);
    }
    let mut lines = Vec::new();
    for edit in edits {
        let old = edit.get("oldText").and_then(Value::as_str).unwrap_or_default();
        let new = edit.get("newText").and_then(Value::as_str).unwrap_or_default();
        lines.extend(old.lines().map(|line| (false, line.to_string())));
        lines.extend(new.lines().map(|line| (true, line.to_string())));
    }
    lines
}

fn tool_card(session: &Entity<Session>, id: u64, tool: &ToolCard, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let summary = summarize(tool);
    let awaiting = tool.state == ToolState::AwaitingApproval;
    let mono = theme.mono_font_family.clone();
    let muted = theme.muted_foreground;

    let edit_diff = if tool.name == "edit" { edit_lines(&tool.args) } else { Vec::new() };
    let write_lines: Vec<String> = if tool.name == "write" {
        tool.args.get("content").and_then(Value::as_str).unwrap_or_default().lines().map(str::to_string).collect()
    } else {
        Vec::new()
    };

    let status: AnyElement = match tool.state {
        ToolState::Pending | ToolState::Running => h_flex()
            .gap_1p5()
            .text_color(muted)
            .child(Spinner::new().xsmall().color(muted))
            .child("运行中")
            .into_any_element(),
        ToolState::AwaitingApproval => div().text_color(color(theme::ACCENT)).child("等待批准").into_any_element(),
        ToolState::Failed => div().text_color(color(theme::REMOVED)).child("失败").into_any_element(),
        ToolState::Denied => div().text_color(muted).child("已拒绝").into_any_element(),
        ToolState::Stopped => div().text_color(muted).child("已中断").into_any_element(),
        ToolState::Done if !edit_diff.is_empty() => {
            let added = edit_diff.iter().filter(|(is_add, _)| *is_add).count();
            let removed = edit_diff.len() - added;
            line_counts(added, removed).into_any_element()
        }
        ToolState::Done if !write_lines.is_empty() => line_counts(write_lines.len(), 0).into_any_element(),
        ToolState::Done => h_flex()
            .gap_1()
            .text_color(color(theme::ADDED))
            .child(icon(Lucide::Check).size_3p5())
            .when_some(tool.duration_ms, |this, ms| this.child(format_duration(ms)))
            .into_any_element(),
    };

    let show_body = tool.expanded || awaiting || (tool.name == "bash" && tool.state == ToolState::Running);
    let limit = if tool.expanded { EXPANDED_LINES } else { PREVIEW_LINES };
    let mut body: Vec<AnyElement> = Vec::new();
    if show_body {
        match tool.name.as_str() {
            "edit" => body.extend(
                edit_diff.iter().take(limit).map(|(is_add, line)| diff_line(*is_add, line, mono.clone())),
            ),
            "write" => body.extend(write_lines.iter().take(limit).map(|line| diff_line(true, line, mono.clone()))),
            _ => {
                if tool.name == "bash" {
                    let command = tool.args.get("command").and_then(Value::as_str).unwrap_or_default();
                    body.push(
                        div()
                            .px_3()
                            .pt_2()
                            .font_family(mono.clone())
                            .text_size(px(12.5))
                            .child(format!("$ {command}"))
                            .into_any_element(),
                    );
                }
                let lines: Vec<&str> = tool.output.lines().collect();
                let skip = if tool.name == "bash" { lines.len().saturating_sub(limit) } else { 0 };
                body.extend(lines.into_iter().skip(skip).take(limit).map(|line| {
                    div()
                        .px_3()
                        .font_family(mono.clone())
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(line.to_string())
                        .into_any_element()
                }));
            }
        }
    }

    let header_session = session.clone();
    let card_border = if awaiting { color(theme::ACCENT) } else { theme.border };
    v_flex()
        .w_full()
        .overflow_hidden()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(card_border)
        .bg(color(theme::CARD))
        .child(
            h_flex()
                .id(("tool-head", id))
                .px_3()
                .py_2()
                .gap_2()
                .text_size(px(13.))
                .cursor_pointer()
                .hover(|style| style.bg(color(theme::SUBTLE)))
                .child(icon(summary.glyph).size_4().text_color(muted))
                .child(div().text_color(muted).flex_shrink_0().child(summary.verb))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_family(mono.clone())
                        .text_size(px(12.5))
                        .child(summary.detail),
                )
                .child(div().flex_shrink_0().text_size(px(12.)).child(status))
                .on_click(move |_, _, cx| header_session.update(cx, |session, cx| session.toggle_expanded(id, cx))),
        )
        .when(!body.is_empty(), |this| {
            this.child(v_flex().w_full().pb_2().border_t_1().border_color(theme.border).children(body))
        })
        .when(awaiting, |this| this.child(approval_footer(session, tool, summary.approval_title, cx)))
        .into_any_element()
}

fn approval_footer(session: &Entity<Session>, tool: &ToolCard, title: &'static str, cx: &App) -> impl IntoElement {
    let choose = |choice: ApprovalChoice| {
        let session = session.clone();
        let call_id = tool.call_id.clone();
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            session.update(cx, |session, cx| session.answer_approval(&call_id, choice, cx));
        }
    };
    v_flex()
        .gap_3()
        .px_3()
        .py_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .gap_2()
                .text_size(px(13.))
                .text_color(color(theme::ACCENT))
                .child(icon(Lucide::ShieldCheck).size_4())
                .child(title),
        )
        .child(
            h_flex()
                .gap_2()
                .child(Button::new(tool_button_id("allow", tool)).primary().small().label("允许").on_click(choose(ApprovalChoice::Allow)))
                .child(
                    Button::new(tool_button_id("allow-session", tool))
                        .outline()
                        .small()
                        .label("本对话内总是允许")
                        .on_click(choose(ApprovalChoice::AllowForSession)),
                )
                .child(div().flex_1())
                .child(Button::new(tool_button_id("deny", tool)).outline().small().label("拒绝").on_click(choose(ApprovalChoice::Deny))),
        )
}

fn tool_button_id(action: &str, tool: &ToolCard) -> SharedString {
    format!("{action}-{}", tool.call_id).into()
}

fn dialog(
    session: &Entity<Session>,
    id: u64,
    title: Option<String>,
    message: Option<String>,
    method: &str,
    options: &[String],
    answered: Option<String>,
    cx: &App,
) -> AnyElement {
    let answer_button = |label: String, answer: UiAnswer, index: usize| {
        let session = session.clone();
        let shown = label.clone();
        Button::new(("dialog", id * 100 + index as u64)).outline().small().label(label).on_click(move |_, _, cx| {
            let answer = answer.clone();
            let shown = shown.clone();
            session.update(cx, |session, cx| session.answer_dialog(id, answer, shown, cx));
        })
    };
    let buttons: Vec<Button> = match (method, &answered) {
        (_, Some(_)) => Vec::new(),
        ("confirm", None) => vec![
            answer_button("确认".to_string(), UiAnswer::Confirmed { confirmed: true }, 0),
            answer_button("取消".to_string(), UiAnswer::Confirmed { confirmed: false }, 1),
        ],
        ("select", None) => options
            .iter()
            .enumerate()
            .map(|(index, option)| answer_button(option.clone(), UiAnswer::Value { value: option.clone() }, index))
            .chain([answer_button("取消".to_string(), UiAnswer::Cancelled { cancelled: true }, options.len())])
            .collect(),
        _ => vec![answer_button("取消".to_string(), UiAnswer::Cancelled { cancelled: true }, 0)],
    };
    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(if answered.is_some() { cx.theme().border } else { color(theme::ACCENT) })
        .bg(color(theme::CARD))
        .text_size(px(13.))
        .when_some(title, |this, title| this.child(div().font_weight(gpui_kit::FontWeight::MEDIUM).child(title)))
        .when_some(message, |this, message| this.child(div().text_color(cx.theme().muted_foreground).child(message)))
        .when_some(answered, |this, answer| this.child(div().text_color(cx.theme().muted_foreground).child(format!("已选择：{answer}"))))
        .when(!buttons.is_empty(), |this| this.child(h_flex().gap_2().flex_wrap().children(buttons)))
        .into_any_element()
}

pub fn diff_line(added: bool, text: &str, mono: SharedString) -> AnyElement {
    let (sign, foreground, background): (&str, Hsla, Hsla) = if added {
        ("+", color(theme::ADDED), color(theme::ADDED_BG))
    } else {
        ("-", color(theme::REMOVED), color(theme::REMOVED_BG))
    };
    h_flex()
        .w_full()
        .bg(background)
        .px_3()
        .gap_3()
        .font_family(mono)
        .text_size(px(12.))
        .child(div().w(px(10.)).flex_shrink_0().text_color(foreground).child(sign))
        .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().child(text.to_string()))
        .into_any_element()
}

pub fn line_counts(added: usize, removed: usize) -> impl IntoElement {
    h_flex()
        .gap_1p5()
        .text_size(px(12.))
        .when(added > 0, |this| this.child(div().text_color(color(theme::ADDED)).child(format!("+{added}"))))
        .when(removed > 0, |this| this.child(div().text_color(color(theme::REMOVED)).child(format!("−{removed}"))))
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} 毫秒")
    } else {
        format!("{:.1} 秒", ms as f64 / 1000.0)
    }
}
