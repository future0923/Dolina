//! Rendering one timeline row. Rows are produced lazily by the virtual list.
//!
//! Tool calls are drawn as one-line steps that expand on click. A run of quiet
//! calls shares one step group (see `step_group`): the first row of the run
//! draws the whole group and the others draw nothing.

mod command_watch;
mod inline_card;
pub(crate) mod step_group;
pub(crate) mod step_plan;
mod subagents;
pub(crate) use subagents::{delegation, team_row, team_step, proposal_row, member_row, relay_row, Relay};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName as Lucide;
use crate::running_feedback::{running_label, running_line, running_mark};
use gpui_kit::component::input::{Escape as InputEscape, Textarea};
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, AvailableSpace, Bounds, ClipboardItem, ContentMask, Element, ElementId, Entity, FocusHandle, Focusable as _,
    FontWeight, GlobalElementId, HighlightStyle, Hsla, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Style, Styled as _, TestSupportExt as _,
    Window, div, px, relative, size,
};
use serde_json::Value;
use dolina_gpui::surface::{CardDisplay, CallState, ToolCall};

use agent_core::{ApprovalOutcome, ItemKind, Level, QuestionAnswer, QuestionKind, Todo, TodoStatus, Tool, ToolStatus};

use crate::session::{Item, Session};
use crate::agents::{self, AgentKind};
use crate::theme::{self, color};
use crate::widgets::{entrance, icon_button, reader_scrollbar, scroll_reader};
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

fn arg(tool: &Tool, key: &str) -> String {
    tool.input.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

pub fn command_of(tool: &Tool) -> String {
    arg(tool, "command").lines().next().unwrap_or_default().to_string()
}

/// A short description of a running tool, for the sidebar and the changes card.
pub fn tool_activity(tool: &Tool) -> String {
    if let Some((source, action)) = mcp_title(tool) {
        return format!("调用 {source} · {action}");
    }
    match tool.name.as_str() {
        "bash" => format!("$ {}", command_of(tool)),
        "edit" | "write" => format!("编辑 {}", arg(tool, "path")),
        "read" => format!("读取 {}", arg(tool, "path")),
        "grep" | "find" => format!("搜索 {}", arg(tool, "pattern")),
        "ls" => format!("列出 {}", arg(tool, "path")),
        name => format!("调用 {name}"),
    }
}

/// `(来源, 动作)` for an MCP call.
pub(crate) fn mcp_title(tool: &Tool) -> Option<(String, String)> {
    let (server, name, args) = mcp_identity(tool)?;
    let source = match server {
        "dolina-memory" | "dolina_memory" => "记忆".to_owned(),
        "dolina-knowledge" | "dolina_knowledge" => "知识库".to_owned(),
        "dolina-computer" | "dolina_computer" => "电脑控制".to_owned(),
        "dolina-images" | "dolina_images" => "图像".to_owned(),
        "dolina-automation" | "dolina_automation" => "自动化".to_owned(),
        "dolina" => "Dolina".to_owned(),
        other => crate::task_sources::agent_label(other)
            .or_else(|| crate::extensions::with_plugin_service(other, |service| service.name.clone()))
            .unwrap_or_else(|| other.to_owned()),
    };
    let text = |key: &str| match &args[key] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let kind = |value: &str| crate::task_sources::agent_kind_label(server,value).unwrap_or_else(||match value { "bug" => "Bug", "task" => "任务", "story" => "需求", _ => "事项" }.to_owned());
    let task_tool = server.starts_with("dolina-");
    let action = match name {
        "list_scheduled_jobs" if task_tool=>"查看可用插件任务".into(),
        "propose_schedule" if task_tool=>format!("生成计划草稿「{}」",text("name")),
        "get_task" if task_tool => format!("读取 {} {}", kind(&text("kind")), text("id")),
        "find_task" if task_tool => format!("按编号查 {}", text("id")),
        "list_my_tasks" if task_tool => "读取我的待办".to_owned(),
        "propose_writeback" if task_tool => format!("提议写回 {} {}", kind(&text("kind")), text("id")),
        "memory_search" if text("query").trim().is_empty() => {
            let scope = memory_scope(args);
            let tags = args["tags"].as_array().is_some_and(|items| items.iter()
                .any(|v| v.as_str().is_some_and(|t| !t.trim().is_empty())));
            let kind = !text("kind").trim().is_empty();
            let action = match (tags, kind) {
                (true, true) => "按标签和类型查看",
                (true, false) => "按标签查看",
                (false, true) => "按类型查看",
                _ => "查看",
            };
            format!("{action}{scope}记忆")
        }
        "memory_search" => format!("搜索「{}」", text("query").trim()),
        "knowledge_search" => format!("搜索「{}」", text("query")),
        "view_image" if image_server(server) => "查看图像".to_owned(),
        "run_script" if computer_server(server) => {
            let title: String = text("title").chars().filter(|ch| !ch.is_control()).take(60).collect();
            if title.trim().is_empty() { "执行脚本".into() } else { title }
        }
        "do_actions" if computer_server(server) => {
            let count = args["actions"].as_array().map_or(0, Vec::len);
            format!("连续操作 {count} 步")
        }
        "click" if computer_server(server) => match clicked_label(&tool.output) {
            Some(label) => format!("点击「{label}」"),
            None => computer_action(name, &text),
        },
        _ if computer_server(server) => computer_action(name, &text),
        _ => name.to_owned(),
    };
    Some((source, action))
}

fn memory_scope(args: &Value) -> &'static str {
    match args["scope"].as_str().unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "project" => "项目",
        "global" => "全局",
        _ => "",
    }
}

// Translate only the built-in empty result for display, including old sessions.
// Preserve tool output for model history, references and external providers.
fn memory_empty_result(tool: &Tool) -> Option<String> {
    let ("dolina-memory" | "dolina_memory", "memory_search", args) = mcp_identity(tool)? else {
        return None;
    };
    let output = tool.output.trim();
    if tool.status != ToolStatus::Done || output.contains('\n') || !output.ends_with(')') {
        return None;
    }
    let scope = memory_scope(args);
    if output.starts_with("Nothing is remembered here yet. (looked in: ") {
        let filtered = args["tags"].as_array().is_some_and(|v| !v.is_empty())
            || args["kind"].as_str().is_some_and(|t| !t.trim().is_empty());
        return Some(if filtered { format!("没有符合条件的{scope}记忆。") } else { format!("暂无{scope}记忆。") });
    }
    (output.starts_with("Nothing remembered matches ") && output.contains(". (looked in: "))
        .then(|| format!("没有符合条件的{scope}记忆。"))
}

fn computer_server(server: &str) -> bool {
    matches!(server, "dolina-computer" | "dolina_computer")
}

/// The name of the element a click pressed, from the driver's report in the
/// result: `Performed AXPress on [6] AXButton "设置"`. The result may be stored
/// as JSON, where the quotes are escaped.
fn clicked_label(output: &str) -> Option<String> {
    let performed = &output[output.find("Performed AX")?..];
    let element = performed.lines().next()?;
    let (_, after_role) = element[element.find("] AX")? + 2..].split_once(' ')?;
    let quoted = after_role.strip_prefix('"').or_else(|| after_role.strip_prefix("\\\""))?;
    let label: String = quoted.chars().take_while(|ch| !matches!(ch, '"' | '\\')).take(24).collect();
    (!label.trim().is_empty()).then_some(label)
}

fn image_server(server: &str) -> bool {
    matches!(server, "dolina-images" | "dolina_images")
}

/// What a computer-control call did, in words: 「读取 微信」, 「输入文字」.
fn computer_action(name: &str, text: &dyn Fn(&str) -> String) -> String {
    let app = text("app");
    let on = |verb: &str| if app.is_empty() { verb.to_owned() } else { format!("{verb} {app}") };
    let quoted = |verb: &str, key: &str| {
        let value: String = text(key).chars().take(24).collect();
        if value.is_empty() { verb.to_owned() } else { format!("{verb}「{value}」") }
    };
    match name {
        "get_app_state" | "get_window_state" | "launch_app" => on("读取"),
        "list_apps" => "列出应用".to_owned(),
        "list_windows" => "列出窗口".to_owned(),
        "click" => on("点击"),
        "perform_secondary_action" => on("执行操作"),
        "type_text" => quoted("输入", "text"),
        "paste" => quoted("粘贴", "text"),
        "press_key" | "hotkey" => quoted("按键", "key"),
        "scroll" => on("滚动"),
        "drag" => on("拖动"),
        "set_value" => quoted("设置为", "value"),
        "select_menu" => on("执行菜单"),
        "view_image" => "查看图像".to_owned(),
        other => other.to_owned(),
    }
}

fn mcp_identity(tool: &Tool) -> Option<(&str, &str, &Value)> {
    if tool.name == "mcpToolCall" {
        return Some((tool.input["server"].as_str()?, tool.input["tool"].as_str()?, &tool.input["arguments"]));
    }
    let (server, name) = tool.name.strip_prefix("mcp__")?.split_once("__")?;
    Some((server, name, &tool.input))
}

// Keep the tool record intact. Only the host's own completed questions get
// a user-style presentation. Skips, failures and unrelated MCP tools stay rows.
fn answered_question(tool: &Tool) -> Option<(SharedString, SharedString, Option<u64>)> {
    if tool.status != ToolStatus::Done { return None; }
    let ("dolina_input", "dolina_ask_user", args) = mcp_identity(tool)? else { return None; };
    let title = args["question"].as_str()?.trim();
    if title.is_empty() { return None; }
    let output: Value = serde_json::from_str(&tool.output).ok()?;
    let result = output.get("structuredContent").unwrap_or(&output);
    let nested;
    let result = if result.get("userAnswer").is_some() { result } else {
        let first = result.get("content").unwrap_or(result).get(0)?;
        nested = serde_json::from_str::<Value>(first.get("text")?.as_str()?).ok()?;
        &nested
    };
    let answer = &result["userAnswer"];
    if !matches!(answer["kind"].as_str(), Some("entered" | "chosen")) { return None; }
    let value = answer["value"].as_str()?.trim();
    if value.is_empty() { return None; }
    Some((title.to_owned().into(), value.to_owned().into(), result["answeredAt"].as_u64()))
}

fn service_call(tool: &Tool) -> Option<(&str, ToolCall<'_>)> {
    let (server, method, args) = mcp_identity(tool)?;
    Some((server, tool_call(tool, method, args)))
}

fn tool_call<'a>(tool: &'a Tool, method: &'a str, args: &'a Value) -> ToolCall<'a> {
    let state = match tool.status {
        ToolStatus::Pending => CallState::Pending,
        ToolStatus::Running => CallState::Running,
        ToolStatus::Done => CallState::Done,
        _ => CallState::Failed,
    };
    ToolCall { method, args, state, output: crate::extensions::images::card_output(&tool.output) }
}

#[cfg(all(test, feature = "ui-test"))]
thread_local! {
    pub(crate) static CARD_DECISIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Card policies can inspect *both* sides of the current call. Keep small
/// decisions in the owning session only, until any tool or turn boundary
/// changes. Never retain an additional copy of a large grouped report.
#[derive(Default)]
pub(crate) struct CardCache {
    scope: (std::path::PathBuf, u64),
    rows: std::collections::HashMap<usize, CardDisplay>,
}

impl CardCache {
    pub(crate) fn clear(&mut self) {
        self.rows.clear();
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn seed_inline(&mut self, project: &std::path::Path, index: usize) {
        self.rows.remove(&index);
        self.resolve(project, index, || CardDisplay::Inline);
    }

    fn resolve(&mut self, project: &std::path::Path, index: usize, policy: impl FnOnce() -> CardDisplay) -> CardDisplay {
        let revision = crate::extensions::library_change();
        if self.scope.0 != project || self.scope.1 != revision {
            self.clear();
            self.scope = (project.to_owned(), revision);
        }
        if let Some(display) = self.rows.get(&index) {
            return display.clone();
        }
        let display = policy();
        if !matches!(&display, CardDisplay::Group(data) if data.len() > 4096) {
            if self.rows.len() >= 1024 { self.clear(); }
            self.rows.insert(index, display.clone());
        }
        display
    }
}

fn card_display(session: &Session, index: usize) -> CardDisplay {
    let items = &session.items;
    let Some(ItemKind::Tool(tool)) = items.get(index).map(|item| &item.kind) else {
        return CardDisplay::Default;
    };
    let Some((server, method, args)) = mcp_identity(tool) else { return CardDisplay::Default };
    let project = session.project();
    session.card_cache.borrow_mut().resolve(project, index, || {
        let call = tool_call(tool, method, args);
        card_policy(project, items, index, server, call)
    })
}

fn card_policy<'a>(project: &std::path::Path, items: &'a [Item], index: usize, server: &str, call: ToolCall<'a>) -> CardDisplay {
    #[cfg(all(test, feature = "ui-test"))]
    CARD_DECISIONS.with(|count| count.set(count.get() + 1));
    let mut previous = items[..index].iter().rev()
        .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
        .filter_map(|item| {
            let ItemKind::Tool(prior) = &item.kind else { return None };
            let (service, method, args) = mcp_identity(prior)?;
            crate::extensions::same_server(service, server).then(|| tool_call(prior, method, args))
        });
    let mut following = items[index+1..].iter()
        .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
        .filter_map(|item| {
            let ItemKind::Tool(next) = &item.kind else { return None };
            let (service, method, args) = mcp_identity(next)?;
            crate::extensions::same_server(service, server).then(|| tool_call(next, method, args))
        });
    crate::workspace::plugin_surface::card_display(project, server, call, &mut previous, &mut following)
}

fn render_recall(session: &Entity<Session>, index: usize, cx: &App) -> Option<(String, AnyElement)> {
    use crate::extensions::{self, knowledge::{self, Hit}, memory::{self, Memory}};
    let state = session.read(cx);
    let next = state.items.get(index + 1);
    if state.loading || state.group.is_some() || next.is_some_and(|item| !matches!(item.kind, ItemKind::User { .. }))
        || next.is_none() && state.is_running()
    {
        return None;
    }
    let items = state.items.get(..=index)?;
    let start = items.iter().rposition(|item| matches!(item.kind, ItemKind::User { .. }))?;
    let user = &items[start];
    let ItemKind::User { text } = &user.kind else { return None; };
    let (_, mut hits) = knowledge::split_context(text);
    let mut memories = Vec::<Memory>::new();
    let mut recalled = std::collections::HashSet::new();
    for item in &items[start + 1..] {
        let ItemKind::Tool(tool) = &item.kind else { continue; };
        if tool.status != ToolStatus::Done || tool.output.len() > 256 * 1024 { continue; }
        match mcp_identity(tool) {
            Some(("dolina-memory" | "dolina_memory", "memory_search", _)) => {
                let root = extensions::root();
                for id in memory::ids_in(&tool.output) {
                    if memories.len() >= 20 { break; }
                    if recalled.insert(id.clone()) && let Some(found) = memory::recalled(&root, &id) {
                        memories.push(found);
                    }
                }
            }
            Some(("dolina-knowledge" | "dolina_knowledge", "knowledge_search" | "knowledge_read", _)) => {
                // Lists are wrapped in an object for Gemini. Older records hold the bare list.
                let result = serde_json::from_str::<Value>(&tool.output).ok().and_then(|value| {
                    let list = value.get("results").cloned().unwrap_or(value);
                    serde_json::from_value::<Vec<Hit>>(list).ok()
                });
                if let Some(result) = result {
                    for hit in result {
                        if hits.len() < 20 && !hits.iter().any(|entry| entry.base == hit.base && entry.path == hit.path && entry.lines == hit.lines) {
                            hits.push(hit);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if hits.is_empty() && memories.is_empty() { return None; }
    let mut counts = vec![];
    if !memories.is_empty() { counts.push(format!("{} 条记忆", memories.len())); }
    if !hits.is_empty() { counts.push(format!("{} 段知识库", hits.len())); }
    let counts = counts.join(" · ");
    let label = format!("检索到 {counts}");
    let id = user.id;
    let open = state.recall_open.contains(&id);
    let toggle = session.clone();
    let key_toggle = toggle.clone();
    let head = step_head(("recall-toggle", id))
        .text_size(px(13.))
        .aria_label(label.clone())
        .aria_expanded(open)
        .child(label)
        .child(chevron(open, 1.))
        .on_click(move |_, _, cx| toggle.update(cx, |state, cx| state.toggle_recall(id, index, cx)))
        .on_key_down(move |event: &gpui_kit::KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                key_toggle.update(cx, |state, cx| state.toggle_recall(id, index, cx));
            }
        });
    let mut block = v_flex().w_full().child(head);
    if !open { return Some((counts, block.into_any_element())); }
    let project = state.project().to_owned();
    let mut rows = Vec::new();
    for (position, memory) in memories.into_iter().enumerate() {
        let marked = memory.recall_feedback.is_some();
        let body = recall_row(memory::kind_name(&memory.kind), memory.text.clone(), memory.scope.label());
        let project = project.clone();
        let owner = session.clone();
        rows.push(if marked {
            body.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child("已标为不对")).into_any_element()
        } else {
            body.child(crate::task_card::card_button(("recall-flag", position), None, "标为不对".into(), false, move |window, cx| {
                match memory::flag_recall(&extensions::root(), &project, &memory) {
                    Ok(()) => {
                        owner.update(cx, |state, cx| state.refresh_task_card(index, cx));
                        window.push_notification("已标为不对，移回候选记忆", cx);
                    }
                    Err(error) => window.push_notification(error, cx),
                }
            })).into_any_element()
        });
    }
    for (position, hit) in hits.into_iter().enumerate() {
        let source = format!("{} · {}:{}–{}", hit.base, hit.path, hit.lines[0], hit.lines[1]);
        let body = recall_row("片段", hit.text.clone(), source);
        let owner = session.clone();
        rows.push(body.child(crate::task_card::card_button(("recall-open-source", position), Some(Lucide::ExternalLink), "打开".into(), false, move |window, cx| {
            let state = owner.read(cx);
            match knowledge::citation_url(&extensions::root(), state.project(), &hit, &state.extension_overrides) {
                Ok(url) => cx.open_url(&url),
                Err(error) => window.push_notification(error, cx),
            }
        })).into_any_element());
    }
    block = block.child(step_body(rows));
    Some((counts, block.into_any_element()))
}

fn recall_row(kind: &'static str, text: String, source: String) -> impl gpui_kit::ParentElement + IntoElement {
    h_flex().items_start().min_w_0().gap(px(10.)).py(px(6.))
        .child(div().flex_none().rounded(px(4.)).px(px(5.)).bg(color(theme::RAISED)).text_size(px(11.)).child(kind))
        .child(v_flex().flex_1().min_w_0().gap(px(4.))
            .child(div().text_size(px(13.)).line_height(relative(1.5)).child(text))
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(source)))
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

/// The message just sent, shown while its agent starts and before the agent records it.
pub(crate) fn launch_row(session: &Entity<Session>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (preview, first) = {
        let state = session.read(cx);
        (state.launch_preview(), state.items.is_empty())
    };
    let Some((text, files, since, label)) = preview else { return div().into_any_element(); };
    let shown = entrance(since, ITEM_ENTRANCE, window, cx);
    let tail = turn_tail(session, crate::session::TurnTail::Live { label, elapsed: since.map(|at| at.elapsed()) }, None, cx);
    div()
        .relative()
        .top(px((1. - shown) * 8.))
        .opacity(shown)
        .w_full()
        .when(!first, |row| row.pt(px(14.)))
        .pb(px(LAST_ROW_PADDING))
        .child(user_message(crate::session::LAUNCH_ROW_ID, text.into(), files, session, false, window, cx))
        .child(div().mt(px(10.)).child(tail))
        .into_any_element()
}

/// One row of the virtual list.
pub(crate) fn render_row(session: &Entity<Session>, index: usize, narrow: bool, plan: &mut step_group::Plan, window: &mut Window, cx: &mut App) -> AnyElement {
    let (hidden, display, span, fork_note, note_first) = {
        let conversation = session.read(cx);
        let display = plan.display(conversation, index);
        let span = plan.locate(conversation, index);
        let hidden = display == CardDisplay::Covered
            || span.is_some_and(|span| span.head != index);
        let fork_note = conversation.fork_origin().filter(|_| conversation.fork_note_row() == Some(index))
            .map(|origin| if origin.from_message { format!("从「{}」分叉，原对话保持不变", origin.title) }
                else { format!("复制自「{}」，之后两边互不影响", origin.title) });
        (hidden, display, span, fork_note, conversation.fork_origin().is_some_and(|origin| origin.inherited_turns == 0))
    };
    let mut recall = render_recall(session, index, cx);
    let tail = {
        let state = session.read(cx);
        // A running step group already says what the turn is doing; the wait line would repeat it.
        let grouped = state.is_running() && span.is_some_and(|span| span.end == index);
        state.turn_tail(index).filter(|tail| !(grouped && matches!(tail, crate::session::TurnTail::Live { .. })))
    }.map(|tail| turn_tail(session, tail, recall.take(), cx));
    let changes = crate::review::render_turn_changes(session, index, cx);
    if hidden && fork_note.is_none() && tail.is_none() && changes.is_none() && recall.is_none() {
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
        (index + 1 == state.items.len() && !state.gate && !state.context_progress() && !state.launch_row(), born,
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
    row.when(!hidden, |row| row.child(render_item(session, index, display, span.map(|s| (s, &*plan)), narrow, window, cx)))
        .when(!hidden, |row| row.children(command_watch::cue(session, index, narrow, window, cx)))
        .when_some(recall, |row, (_, recall)| row.child(div().mt(px(10.)).child(recall)))
        .children(changes)
        .when_some(tail, |row, tail| row.child(div().when(!hidden, |this| this.mt(px(10.))).child(tail)))
        .when_some(note, |row, note| row.child(note.mt(px(if hidden { 0. } else { 10. }))))
        .into_any_element()
}

fn render_item(session: &Entity<Session>, index: usize, display: CardDisplay, group: Option<(step_plan::Span, &step_group::Plan)>, narrow: bool, window: &mut Window, cx: &mut App) -> AnyElement {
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
    if let Some((span, plan)) = group.filter(|(span, _)| span.head == index) {
        return step_group::row(session, span, plan, window, cx);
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
            if let Some((question, answer, at)) = answered_question(tool) {
                return message_bubble(id, answer, vec![], session, false, Some((question, at)), window, cx);
            }
            let expand = StepLayout {
                expanded: item.expanded, fresh_lines: item.fresh_lines, narrow,
                inline: display == CardDisplay::Inline && tool.status == ToolStatus::Done,
            };
            if matches!(display, CardDisplay::Append | CardDisplay::Replace | CardDisplay::Group(_))
                && tool.status == ToolStatus::Done
                && let Some((server, call)) = service_call(tool)
            {
                let (server, method) = (server.to_owned(), call.method.to_owned());
                let output = match &display {
                    CardDisplay::Group(group) => group.clone(),
                    _ => call.output.to_owned(),
                };
                let project = session_ref.project().to_owned();
                let panel = item.images_panel;
                let mut step_tool = (display == CardDisplay::Append).then(|| tool.clone());
                if let Some(card) = crate::workspace::plugin_surface::conversation_card(format!("plugin-card-{:?}-{id}", session.entity_id()), &project, &server, &method, &output, window, cx) {
                    if let Some(mut step_tool) = step_tool.take() {
                        step_tool.output = output;
                        let step = tool_row(session,id,&step_tool,expand,step_kind(&step_tool.name),&[&step_tool],fold,window,cx);
                        return v_flex().w_full().gap(px(14.)).child(step).child(card).into_any_element();
                    }
                    return card;
                }
                // A provider may decline a malformed receipt. Keep the normal
                // tool and image panel available in that case.
                let state = session.read(cx);
                let Some(ItemKind::Tool(tool)) = state.items.get(index).filter(|item| item.id == id).map(|item| &item.kind) else {
                    return div().into_any_element();
                };
                return tool_with_images(session, id, tool, expand, panel, fold, window, cx);
            }
            if let Some((name, task)) = crew_call(tool) {
                return crew_step(session, item, tool, &name, &task, fold, window, cx);
            }
            if let Some(name) = crate::session::native_member_name(tool) {
                return subagent_step(session, item, tool, name, fold, window, cx);
            }
            if tool.name == "view_image" && tool.input["paths"].is_array() && mcp_identity(tool).is_none() {
                // Codex's built-in image viewer reports the local files it read.
                let paths: Vec<std::path::PathBuf> = tool.input["paths"].as_array().into_iter().flatten()
                    .filter_map(|path| path.as_str()).map(std::path::PathBuf::from)
                    .filter(|path| path.is_file()).collect();
                if !paths.is_empty() {
                    let (open, changed) = item.images_panel.map_or((false, None), |(open, at)| (open, Some(at)));
                    return image_step(session, id, crate::extensions::images::Origin::Read, &paths, open, Fold::new(open, changed, cx.reduce_motion()));
                }
            }
            if crate::extensions::images::has_records(&tool.output) {
                return tool_with_images(session, id, tool, expand, item.images_panel, fold, window, cx);
            }
            let kind = if item.watch.is_some() { StepKind::Run } else { step_kind(&tool.name) };
            tool_row(session, id, tool, expand, kind, &[tool], fold, window, cx)
        }
        ItemKind::Notice { text, level } => session_grant_line(session, id, cx)
            .or_else(|| member_approval_line(session_ref, id, cx))
            .unwrap_or_else(|| notice(text.clone().into(), *level)),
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

    fn output(self, region: TimelineScroll, text: SharedString, font_size: f32, line_height: f32, family: Option<SharedString>) -> AnyElement {
        let height = region.height;
        self.body(step_body(vec![region.into_any_element()]), Rc::new(move |width, window, style| {
            let mut style = style.clone();
            if let Some(family) = &family { style.font_family = family.clone(); }
            let rows = wrapped_rows(window, &style, &text, px(font_size), width - px(35.));
            px(14. + (line_height * rows as f32).min(height))
        }))
    }
}

pub(crate) use dolina_gpui::theme::{ease, mono};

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

pub(crate) fn user_message(id: u64, text: SharedString, files: Vec<crate::attachments::Attachment>, source: &Entity<Session>,
    fork: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    message_bubble(id, text, files, source, fork, None, window, cx)
}

fn message_bubble(id: u64, text: SharedString, files: Vec<crate::attachments::Attachment>, source: &Entity<Session>,
    fork: bool, reply: Option<(SharedString, Option<u64>)>, window: &mut Window, cx: &mut App) -> AnyElement {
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
    let (text, citations, message) = if let Some((question, _)) = &reply {
        let message = v_flex().min_w_0().gap(px(5.))
            .child(div().opacity(0.66).child(question.clone()))
            .child(div().child(text.clone())).into_any_element();
        (text, Vec::new(), message)
    } else {
        let (visible, citations) = crate::extensions::knowledge::split_context(&text);
        let text: SharedString = crate::group::display_text(visible).to_owned().into();
        let text = if session.agent == crate::agents::AgentKind::Pi {
            agent_pi::display_skill_prompt(&text).map_or(text, SharedString::from)
        } else { text };
        let message = crate::message_refs::body(&text, session.extension_overrides.task.as_ref(), &session.cwd, &[], false,
            crate::slash::commands(session, cx), cx.theme().mono_font_family.clone()).into_any_element();
        (text, citations, message)
    };
    let copied = text.clone();
    let tiles = files.iter().enumerate().map(|(index, file)| {
        let preview = files.clone();
        crate::attachments::tile(file, index, true, false, None,
            move |origin, window, cx| crate::attachments::preview(preview.clone(), index, origin, window, cx),
            None::<fn(&mut Window, &mut App)>, window, cx)
    }).collect::<Vec<_>>();
    let focus = window.use_keyed_state(format!("message-focus-{}-{id}", source.entity_id().as_u64()), cx, |_, cx| cx.focus_handle());
    let focus: FocusHandle = focus.read(cx).clone();
    let task_visibility = files.iter().any(|file| file.task_link().is_some()).then(||
        window.use_keyed_state(format!("message-task-{}-{id}",source.entity_id().as_u64()),cx,|_,_|std::cell::Cell::new(None)));
    let session = source.read(cx);
    let group = reply.is_none() && session.group.is_some();
    if let Some(edit) = session.message_edit.as_ref().filter(|edit| edit.row == id) {
        return message_editor(source, edit, tiles, window, cx);
    }
    let launching = id == crate::session::LAUNCH_ROW_ID;
    let can_edit = reply.is_none() && !launching && session.can_edit_message(id, cx);
    let timestamp = reply.as_ref().and_then(|(_, at)| *at)
        .or_else(|| session.index_of(id).and_then(|index| session.items[index].sent_at)).and_then(message_time);
    let copy_label = if reply.is_some() { "复制回答" } else { "复制" };
    let edit_source = source.clone();
    let edit_focus = focus.clone();
    let plugin_menu = reply.is_none() && !launching && (!crate::plugins::declarative::menu_rows(session, crate::plugins::declarative::MenuLocation::Message, cx).is_empty()
        || task_visibility.is_some_and(|cached| {
            // Checking the current task connection reads the library and credentials metadata.
            // Cache visibility during hover animations; menu actions still recheck the live target.
            let stamp = (crate::extensions::library_change(), crate::task_sources::connection_version(),
                session.status(), session.items.len(), session.archived(), session.task_card_busy,
                session.task_card.as_ref().map(|card|card.decision));
            let previous = cached.read(cx).get();
            if let Some((old, visible)) = previous && old == stamp { visible } else {
                let visible = session.manual_task_card(id).is_some();
                cached.read(cx).set(Some((stamp,visible)));
                visible
            }
        }));
    let session_id = source.entity_id();
    let controls = h_flex().id(("message-actions", id)).relative().gap(px(2.)).opacity(opacity)
        .when(group, |bar| bar.left(px((1. - opacity) * 4.)))
        .when(!group && !cx.reduce_motion(), |bar| bar.top(px((opacity - 1.) * 3.)))
        .in_focus(|style| style.opacity(1.).left(px(0.)).top(px(0.)))
        .when_some(timestamp.filter(|_| !group), |bar, (short, full)| bar.child(
            div().id(("message-time", id)).mr(px(6.)).text_size(px(12.)).text_color(color(theme::FAINT))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx))
                .child(short),
        ))
        .child(keyboard(icon_button(("copy-message", id), Lucide::Copy, if group { 26. } else { 24. }), copy_label)
            .test_support()
            .when(!group, |button| button.text_color(color(theme::FAINT)))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(copy_label).build(window, cx))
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
            })))
        .when(plugin_menu, |bar| bar.child(keyboard(icon_button(("message-plugin-menu", id), Lucide::Ellipsis, 24.), "消息的插件动作")
            .test_support().text_color(color(theme::FAINT))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("消息的插件动作").build(window, cx))
            .on_click(move |event, window, cx| {
                let at = event.position();
                Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_message_plugin_menu(session_id, id, at, window, cx));
            })));
    let body = v_flex().min_w_0().max_w(relative(0.78)).items_end().gap(px(6.))
        .when(!tiles.is_empty(), |body| body.child(h_flex().min_w_0().flex_wrap().justify_end().gap(px(6.)).children(tiles)))
        .when(!text.is_empty(), |body| body.child(div().px(px(16.)).py(px(10.)).rounded(px(if reply.is_some() { 22. } else { 18. }))
            .bg(color(theme::USER_BG)).text_color(color(theme::USER_TEXT)).text_size(px(14.)).line_height(relative(1.6)).child(message)))
        .when(!citations.is_empty(), |body| {
            let key_hits = citations.clone();
            body.child(crate::extensions::settings::action(("knowledge-citations", id), Some(Lucide::FileText),
                format!("参考了 {} 个片段", citations.len()), false)
                .on_click(move |_, window, cx| crate::extensions::settings::show_citations(citations.clone(), window, cx))
                .on_key_down(move |event: &gpui_kit::KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        crate::extensions::settings::show_citations(key_hits.clone(), window, cx);
                    }
                }))
        });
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

pub(crate) fn message_time(at: u64) -> Option<(String, String)> {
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

type StepButton = gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>;

fn step_button(id: impl Into<ElementId>) -> StepButton {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button).tab_index(0)
        .w_full()
        .min_w_0()
        .min_h(px(24.))
        .gap(px(9.))
        .text_size(px(14.))
        .cursor_pointer()
}

fn step_head(id: impl Into<ElementId>) -> StepButton {
    step_button(id)
        .text_color(color(theme::MUTED))
        .hover(|style| style.text_color(color(theme::TEXT_2)))
        .focus_visible(|style| style.text_color(color(theme::TEXT)).bg(color(theme::HOVER)))
}

const STEP_REST: theme::Tone = theme::Tone::new(0x898990, 0x96969b);
const STEP_ACTIVE: theme::Tone = theme::Tone::new(0xffffff, 0x101012);

/// Keep hover and keyboard focus local to the rendered row. Its timing and
/// chevron always occupy the same space, including on a truncated command.
#[derive(IntoElement)]
struct Disclosure {
    id: ElementId,
    build: Box<dyn FnOnce(StepButton, f32) -> StepButton>,
}

impl gpui_kit::RenderOnce for Disclosure {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use gpui_kit::base::motion::{Transition, transition};
        let key = ElementId::NamedChild(self.id.clone().into(), "step-interaction".into());
        let state = window.use_keyed_state(key, cx, |_, cx| (false, cx.focus_handle().tab_index(0).tab_stop(true)));
        let (hovered, focus) = state.read(cx).clone();
        let active = hovered || (window.last_input_was_keyboard() && focus.is_focused(window));
        let alpha = transition(self.id.clone(), if active { 1. } else { 0. },
            Transition::new(Duration::from_millis(120)).ease(|t| ease(t, [0.25, 0.1, 0.25, 1.])), window, cx);
        let button = step_button(self.id)
            .track_focus(&focus)
            .text_color(color(STEP_REST).blend(theme::alpha(STEP_ACTIVE, alpha)))
            .rounded(px(6.))
            .focus_visible(|style| style.bg(color(theme::MAIN)).shadow(vec![gpui_kit::BoxShadow {
                color: color(theme::ACCENT), offset: gpui_kit::point(px(0.), px(0.)),
                blur_radius: px(0.), spread_radius: px(2.), inset: false,
            }]))
            .on_hover(move |over, _, cx| state.update(cx, |state, cx| {
                state.0 = *over;
                cx.notify();
            }));
        (self.build)(button, alpha)
    }
}

fn disclosure(id: impl Into<ElementId>, build: impl FnOnce(StepButton, f32) -> StepButton + 'static) -> AnyElement {
    Disclosure { id: id.into(), build: Box::new(build) }.into_any_element()
}

fn tool_disclosure(
    key: &'static str, session: &Entity<Session>, id: u64, open: bool,
    build: impl FnOnce(StepButton, f32) -> StepButton + 'static,
) -> AnyElement {
    let session = session.clone();
    disclosure((key, id), move |header, alpha| {
        // GPUI sends a click on Enter/Space key-up for the focused button.
        let header = header.aria_expanded(open).on_click(toggle(&session, id));
        build(header, alpha)
    })
}

fn disclosure_chevron(angle: f32, alpha: f32) -> Icon {
    chevron(true, angle).text_color(theme::alpha(theme::FAINT, alpha))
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

#[derive(Clone, Copy)]
struct StepLayout {
    expanded: bool,
    inline: bool,
    fresh_lines: Option<(usize, Instant)>,
    narrow: bool,
}

fn tool_row(
    session: &Entity<Session>,
    id: u64,
    tool: &Tool,
    layout: StepLayout,
    kind: StepKind,
    members: &[&Tool],
    fold: Fold,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let command = command_of(tool);
    let expanded = layout.expanded;
    let target = match kind {
        StepKind::Run => command.clone(),
        _ => tool_activity(tool),
    };
    let mcp = session.read(cx).mcp_call(&tool.call_id).map(|call| mcp_line(id, call, cx));
    if let Some(McpLine::Waiting(line)) = mcp { return line; }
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
    let approval_line = session_grant_line(session, id, cx).or_else(|| match &tool.approval {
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
    });
    let approval_line = approval_line.or(match mcp {
        Some(McpLine::Resolved(line)) => Some(line),
        _ => None,
    });
    let step = match kind {
        _ if layout.inline => inline_card::row(session, id, tool, expanded, fold, None, cx),
        StepKind::Browse => browse_step(session, id, expanded, fold, members, cx),
        StepKind::Edit => edit_step(session, id, expanded, fold, members, cx),
        StepKind::Run => run_step(session, id, tool, layout, fold, window, cx),
        StepKind::Other => other_step(session, id, tool, expanded, fold, cx),
    };
    match approval_line {
        Some(line) => v_flex().w_full().gap(px(10.)).child(line).child(step).into_any_element(),
        None => step,
    }
}

fn member_approval_line(session: &Session, id: u64, cx: &App) -> Option<AnyElement> {
    use crate::session::approval::MemberDecision;
    let target = Some("dolina-crew · 子智能体独立测试".to_owned());
    Some(match session.member_decision(id)? {
        MemberDecision::Waiting => waiting_line(Lucide::ShieldCheck, "等你批准", target, "在下方处理", cx),
        MemberDecision::Once => resolved_line(Lucide::ShieldCheck, color(theme::GREEN), "已允许这一次".into(), target, None, cx),
        MemberDecision::Denied => resolved_line(Lucide::ShieldX, color(theme::RED), "已拒绝".into(), target, None, cx),
        MemberDecision::Cancelled => resolved_line(Lucide::ShieldCheck, color(theme::FAINT), "审批已取消".into(), target, None, cx),
    })
}

fn session_grant_line(session: &Entity<Session>, id: u64, cx: &App) -> Option<AnyElement> {
    let (summary, active, reused) = session.read(cx).grant_line(id)?;
    let label = match (active, reused) {
        (true, false) => "本次对话已允许",
        (true, true) => "已按本次对话授权允许",
        (false, false) => "已撤回本次对话授权",
        (false, true) => "已允许",
    };
    let click = session.clone();
    let keyboard = session.clone();
    Some(h_flex().w_full().gap(px(9.)).text_size(px(14.)).text_color(color(theme::MUTED))
        .child(icon(Lucide::ShieldCheck).size(px(16.)).text_color(color(if active { theme::GREEN } else { theme::FAINT })))
        .child(div().flex_none().child(label))
        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
            .font_family(mono(cx)).text_size(px(13.)).text_color(color(theme::TEXT_2)).child(summary.to_owned()))
        .when(active, |row| row.child(div().id(("revoke-session", id)).test_support().role(Role::Button)
            .aria_label("撤回授权").tab_index(0).flex_none().ml(px(6.)).rounded(px(3.)).underline().cursor_pointer()
            .hover(|style| style.text_color(color(theme::TEXT_2)))
            .border_1().border_color(gpui_kit::transparent_black()).focus_visible(|style| style.border_color(color(theme::ACCENT)))
            .on_click(move |_, _, cx| click.update(cx, |s, cx| s.revoke_grant(id, cx)))
            .on_key_down(move |event, _, cx| if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                keyboard.update(cx, |s, cx| s.revoke_grant(id, cx));
            }).child("撤回授权")))
        .into_any_element())
}

enum McpLine {
    Waiting(AnyElement),
    Resolved(AnyElement),
}

/// The line for an MCP write call Dolina asked about or let through on a project approval.
fn mcp_line(id: u64, call: &crate::session::McpCall, cx: &App) -> McpLine {
    use crate::extensions::approval::Outcome;
    if let Some(app) = &call.app {
        let target = Some(app.clone());
        let line = match call.state {
            crate::session::McpState::Waiting(_) => {
                return McpLine::Waiting(waiting_line(Lucide::Monitor, "等你允许操作", target, "在下方处理", cx));
            }
            crate::session::McpState::Decided(Outcome::Denied) =>
                resolved_line(Lucide::ShieldX, color(theme::RED), "已拒绝操作".into(), target, None, cx),
            crate::session::McpState::Decided(Outcome::Project | Outcome::Auto) =>
                resolved_line(Lucide::ShieldCheck, color(theme::GREEN), "已始终允许操作".into(), target, None, cx),
            crate::session::McpState::Decided(Outcome::Once | Outcome::Session) =>
                resolved_line(Lucide::ShieldCheck, color(theme::GREEN), "本次对话允许操作".into(), target, None, cx),
        };
        return McpLine::Resolved(line);
    }
    let target = format!("{} · {}", call.source.as_deref().unwrap_or(&call.server), call.tool);
    let outcome = match call.state {
        crate::session::McpState::Waiting(_) => {
            return McpLine::Waiting(waiting_line(Lucide::ShieldCheck, "等你批准", Some(target), "在下方处理", cx));
        }
        crate::session::McpState::Decided(outcome) => outcome,
    };
    let project = call.project.as_deref().map(|path| crate::store::project_name(std::path::Path::new(path))).unwrap_or_default();
    let line = match outcome {
        Outcome::Session => resolved_line(Lucide::ShieldCheck,color(theme::GREEN),"本次对话已允许".into(),Some(target),None,cx),
        Outcome::Once => resolved_line(Lucide::ShieldCheck, color(theme::GREEN), "已允许这一次".into(), Some(target), None, cx),
        Outcome::Denied => resolved_line(Lucide::ShieldX, color(theme::RED), "已拒绝".into(), Some(target), None, cx),
        Outcome::Project | Outcome::Auto => {
            let (before, after) = if outcome == Outcome::Auto {
                (format!("已按 {project} 的项目批准允许"), None)
            } else {
                ("已允许".to_owned(), Some(format!("，以后在 {project} 内不再询问")))
            };
            h_flex()
                .w_full()
                .gap(px(9.))
                .text_size(px(14.))
                .text_color(color(theme::MUTED))
                .child(icon(Lucide::ShieldCheck).size(px(16.)).text_color(color(theme::GREEN)))
                .child(h_flex().min_w_0().overflow_hidden().whitespace_nowrap()
                    .child(div().flex_none().child(before))
                    .child(div().ml(px(9.)).min_w_0().overflow_hidden().text_ellipsis().font_family(mono(cx))
                        .text_size(px(13.)).text_color(color(theme::TEXT_2)).child(target))
                    .when_some(after, |row, after| row.child(div().flex_none().child(after)))
                    .child(div().id(("mcp-rule-manage", id)).test_support().role(Role::Link).aria_label("管理项目批准")
                        .tab_index(0).flex_none().ml(px(6.)).rounded(px(3.)).underline().cursor_pointer()
                        .text_color(color(theme::MUTED))
                        .hover(|style| style.text_color(color(theme::TEXT_2)))
                        .border_1().border_color(gpui_kit::transparent_black()).focus_visible(|style| style.border_color(color(theme::ACCENT)))
                        .on_click(|_, window, cx| crate::extensions::settings::show_project_rules(window, cx))
                        .on_key_down(|event, window, cx| if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            crate::extensions::settings::show_project_rules(window, cx);
                        })
                        .child("管理")))
                .into_any_element()
        }
    };
    McpLine::Resolved(line)
}

fn step_tint(lit: bool, base: theme::Tone) -> gpui_kit::Hsla {
    color(if lit { theme::TEXT } else { base })
}

fn step_contents(lit: bool) -> gpui_kit::Div {
    h_flex().gap(px(9.)).min_w_0().when(lit, |row| row.text_color(color(theme::TEXT)))
}

fn tool_header(
    id: u64, running: bool, open: bool, session: &Entity<Session>, angle: f32,
    meta: Option<(ToolStatus, Option<u64>)>,
    contents: impl Fn(bool) -> AnyElement + 'static,
) -> AnyElement {
    let contents = if running { running_line(("tool-sweep", id), contents) } else { contents(false) };
    tool_disclosure("step", session, id, open, move |header, alpha| {
        header.child(contents)
            .children(meta.and_then(|(status, duration)| step_meta(status, duration, alpha)))
            .child(disclosure_chevron(angle, alpha))
    })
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
    let wrap = session.read(cx).link.is_some();
    let font = mono(cx);
    let head = tool_header(id, running, open, session, fold.angle, None, move |lit| {
        step_contents(lit)
            .child(icon(Lucide::Eye).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().flex_none().child(title.clone()))
            .child(h_flex().min_w_0().overflow_hidden().gap(px(6.)).when(wrap, |row| row.flex_wrap().gap_y(px(3.))).font_family(font.clone()).children(chips.iter().cloned().map(|text| {
                div().flex_none().px(px(7.)).py(px(1.)).rounded(px(5.)).bg(color(theme::RAISED))
                    .when(wrap, |chip| chip.max_w_full().whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .text_color(step_tint(lit, theme::TEXT_2)).text_size(px(12.)).child(text)
            })))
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
        tool_header(id, true, open, session, fold.angle, None, move |lit| content(lit)
            .when(failed, |row| row.child(failure(lit))).into_any_element())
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

fn command_duration(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms} 毫秒"),
        1000..60000 if ms % 1000 != 0 => format!("{:.1} 秒", ms as f64 / 1000.),
        _ => format_ms(ms),
    }
}

/// Grouped commands already describe failures and interruptions in the verb.
fn command_timing(status: ToolStatus, duration: Option<u64>, alpha: f32) -> Option<AnyElement> {
    let ms = duration?;
    let (tone, mark) = match status {
        ToolStatus::Done => (theme::GREEN, "✓ "),
        ToolStatus::Failed => (theme::RED, ""),
        ToolStatus::Stopped => (theme::FAINT, ""),
        _ => return None,
    };
    Some(div().flex_none().text_size(px(12.5)).opacity(alpha).text_color(color(tone))
        .child(format!("{mark}{}", command_duration(ms))).into_any_element())
}

/// Keep failures visible even with the pointer outside the row.
fn step_meta(status: ToolStatus, duration: Option<u64>, alpha: f32) -> Option<AnyElement> {
    let meta = h_flex().flex_none().text_size(px(12.5));
    match status {
        ToolStatus::Stopped => Some(meta.text_color(color(theme::FAINT)).child("已停止").into_any_element()),
        ToolStatus::Failed => Some(meta.gap(px(4.)).text_color(color(theme::RED))
            .child(if duration.is_some() { "✕" } else { "✕ 失败" })
            .children(command_timing(status, duration, alpha))
            .into_any_element()),
        _ => command_timing(status, duration, alpha),
    }
}

/// One bounded region per timeline item. The header and actions stay outside.
#[derive(IntoElement)]
struct TimelineScroll {
    key: String,
    id: ElementId,
    label: &'static str,
    height: f32,
    content: gpui_kit::Div,
}

impl TimelineScroll {
    fn item(session: &Entity<Session>, id: (&'static str, u64), label: &'static str, height: f32, content: gpui_kit::Div) -> Self {
        let key = format!("{}-{}-{}", id.0, session.entity_id().as_u64(), id.1);
        Self { key, id: id.into(), label, height, content }
    }

    fn named(key: String, label: &'static str, content: gpui_kit::Div) -> Self {
        Self { id: SharedString::from(key.clone()).into(), key, label, height: OUTPUT_HEIGHT, content }
    }
}

pub(crate) fn member_output(key: String, content: gpui_kit::Div) -> impl IntoElement {
    TimelineScroll::named(key, "成员输出", content)
}

impl gpui_kit::RenderOnce for TimelineScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = self.key;
        let scroll = window.use_keyed_state(key.clone(), cx, |_, _| gpui_kit::ScrollHandle::new()).read(cx).clone();
        let keys = scroll.clone();
        let content = self.content.w_full().pr(px(10.));
        #[cfg(all(test, feature = "ui-test"))]
        let content = content.id(match &self.id {
            ElementId::NamedInteger(_, n) => ElementId::from(("scroll-content", *n)),
            _ => SharedString::from(format!("{key}-content")).into(),
        }).test_support();
        let viewport = div().id(self.id).test_support().max_h(px(self.height)).overflow_y_scroll()
                .track_scroll(&scroll).tab_index(0).role(Role::Region).aria_label(self.label)
                .focus_visible(|style| style.shadow(vec![gpui_kit::BoxShadow {
                    color: color(theme::FAINT), offset: gpui_kit::point(px(0.), px(0.)),
                    blur_radius: px(0.), spread_radius: px(1.), inset: false,
                }]))
                .on_key_down(move |event, window, cx| scroll_reader(event, &keys, window, cx))
                .child(content);
        // Participate in the parent MessageScroller's gesture ownership. The
        // inner viewport claims the wheel only when it actually overflows.
        div().relative().w_full()
            .child(gpui_kit::base::ScrollBounce::new(SharedString::from(format!("timeline-scroll-{key}")), &scroll, viewport).enabled(false))
            .child(reader_scrollbar(&scroll))
    }
}

const COMMAND_PREVIEW_LINES: usize = 2;
const COMMAND_PREVIEW_LINE: f32 = 12.5 * 1.65;

struct CommandTip {
    command: SharedString,
    scroll: gpui_kit::ScrollHandle,
}

impl gpui_kit::Render for CommandTip {
    fn render(&mut self, window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let body = div().id("command-tip-body").test_support().w_full()
            .max_h((size.height * 0.55).min(px(360.)) - px(22.))
            .overflow_y_scroll().track_scroll(&self.scroll)
            .font_family(mono(cx)).text_size(px(12.5)).line_height(px(20.)).text_color(color(theme::TEXT_2))
            .child(gpui_kit::base::SelectableText::new("command-tip-text", self.command.clone()));
        div().id("command-tip").test_support().occlude().w((size.width - px(24.)).min(px(620.)))
            .px(px(12.)).py(px(10.)).border_1().border_color(color(theme::LINE))
            .rounded(px(8.)).bg(color(theme::RAISED_2))
            .shadow(vec![gpui_kit::BoxShadow { color: theme::shadow(0.2, 0.2),
                offset: gpui_kit::point(px(0.), px(4.)), blur_radius: px(16.), spread_radius: px(0.), inset: false }])
            .child(div().relative().w_full()
                .child(gpui_kit::base::ScrollBounce::new("command-tip-scroll", &self.scroll, body).enabled(false))
                .child(reader_scrollbar(&self.scroll)))
    }
}

/// Measure at the actual column width, so short commands don't open a tooltip.
fn command_preview(id: u64, command: SharedString, cx: &App) -> impl IntoElement {
    let width = Rc::new(std::cell::Cell::new(px(0.)));
    let measured = width.clone();
    let full = command.clone();
    div().w_full().min_w_0()
        .on_children_prepainted(move |children, _, _| {
            if let Some(row) = children.first() { measured.set(row.size.width); }
        })
        .child(div().id(("command-preview", id)).test_support().w_full().min_w_0()
            .font_family(mono(cx)).text_size(px(12.5)).line_height(px(COMMAND_PREVIEW_LINE))
            .text_color(color(theme::TEXT_2)).overflow_hidden().text_ellipsis().line_clamp(COMMAND_PREVIEW_LINES)
            .max_h(px(COMMAND_PREVIEW_LINE * COMMAND_PREVIEW_LINES as f32))
            .hoverable_tooltip(move |window, cx| {
                let mut style = window.text_style();
                style.font_family = mono(cx);
                if wrapped_rows(window, &style, &full, px(12.5), width.get()) <= COMMAND_PREVIEW_LINES {
                    return cx.new(|_| gpui_kit::Empty).into();
                }
                cx.new(|_| CommandTip { command: full.clone(), scroll: gpui_kit::ScrollHandle::new() }).into()
            })
            .child(gpui_kit::base::SelectableText::new(("command-text", id), command)))
}

const OUTPUT_HEIGHT: f32 = 180.;
const COMMAND_LINE_HEIGHT: f32 = 12.5 * 1.75;

fn run_step(
    session: &Entity<Session>,
    id: u64,
    tool: &Tool,
    StepLayout { expanded, fresh_lines, narrow, .. }: StepLayout,
    fold: Fold,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let running = tool.status == ToolStatus::Running;
    let watch = session.read(cx).watch(id);
    let command = command_of(tool);
    let font = mono(cx);
    let label = if let Some(watch) = watch { watch.label() } else if running { "正在运行" } else if tool.status == ToolStatus::Pending { "等待运行" } else { "运行了" };
    let gap = px(if watch.is_none() { 9. } else if narrow { 6. } else { 8. });
    let contents = move |lit| step_contents(lit).gap(gap)
        .child(icon(Lucide::SquareTerminal).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
        .child(div().flex_none().child(label))
        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
            .font_family(font.clone()).text_size(px(13.)).child(command.clone()))
        .into_any_element();
    let row = if running { running_line(("tool-sweep", id), contents) } else { contents(false) };
    let timing = watch.map(|watch| watch.timing(narrow));
    let (status, duration) = (tool.status, tool.duration_ms);
    let head = tool_disclosure("step", session, id, expanded, move |header, alpha| {
        let meta = match timing {
            Some(time) => Some(h_flex().flex_none().ml_auto().opacity(alpha).child(time).into_any_element()),
            None => step_meta(status, duration, alpha),
        };
        header.gap(gap).child(row).children(meta).child(disclosure_chevron(fold.angle, alpha))
    });
    let preview = watch.is_some() || tool.input["command"].as_str().is_some_and(|text| text.len() > 64 || text.contains('\n'));
    let body = (fold.height > 0. && (preview || !tool.output.trim().is_empty())).then(|| {
        let lines: Vec<&str> = tool.output.lines().collect();
        let skip = lines.len().saturating_sub(OUTPUT_LINES);
        // Lines from the latest live update fade in.
        let (fresh_count, fresh_started) = fresh_lines.map_or((0, None), |(count, started)| (count, Some(started)));
        let fresh_opacity = entrance(fresh_started, LINE_FADE, window, cx);
        let first_fresh = lines.len().saturating_sub(fresh_count);
        let full: Option<SharedString> = preview.then(|| format!("$ {}", arg(tool, "command")).into());
        let has_output = !lines.is_empty();
        let many = lines.len() as f32 * COMMAND_LINE_HEIGHT >= OUTPUT_HEIGHT;
        let contents: SharedString = if many { "".into() } else { lines.join("\n").into() };
        let output = lines.into_iter().enumerate().skip(skip).map(|(number, line)| {
            div().when(number >= first_fresh, |this| this.opacity(fresh_opacity))
                .child(if line.is_empty() { "\u{00a0}".to_string() } else { line.to_string() })
        });
        let body = step_body(vec![
            v_flex()
                .font_family(mono(cx))
                .text_size(px(12.5))
                .line_height(relative(1.75))
                .text_color(color(theme::MUTED))
                .when_some(full.clone(), |v, text| v.child(div().when(has_output, |d| d.mb(px(6.)))
                    .child(command_preview(id, text, cx))))
                .when(has_output, |v| v.child(TimelineScroll::item(
                    session, ("command-output", id), "命令输出", OUTPUT_HEIGHT, div().children(output),
                )))
                .into_any_element(),
        ]);
        let font = mono(cx);
        fold.body(body, Rc::new(move |width, window, style| {
            let mut style = style.clone();
            style.font_family = font.clone();
            let height = |text: &SharedString, inset| COMMAND_LINE_HEIGHT *
                wrapped_rows(window, &style, text, px(12.5), width - px(inset)) as f32;
            let command = full.as_ref().map_or(0., |text| {
                let rows = wrapped_rows(window, &style, text, px(12.5), width - px(25.));
                rows.min(COMMAND_PREVIEW_LINES) as f32 * COMMAND_PREVIEW_LINE + if has_output { 6. } else { 0. }
            });
            let output = if many { OUTPUT_HEIGHT } else if has_output {
                height(&contents, 35.).min(OUTPUT_HEIGHT)
            } else { 0. };
            px(14. + command + output)
        }))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn other_step(session: &Entity<Session>, id: u64, tool: &Tool, expanded: bool, fold: Fold, cx: &App) -> AnyElement {
    let running = tool.status == ToolStatus::Running;
    let name = match mcp_title(tool) {
        Some((source, action)) => format!("{source} · {action}"),
        None => tool.name.clone(),
    };
    let font = mono(cx);
    let label = if running { "正在调用" } else if tool.status == ToolStatus::Pending { "等待调用" } else { "调用了" };
    let (status, duration) = (tool.status, tool.duration_ms);
    let head = tool_header(id, running, expanded, session, fold.angle, Some((status, duration)), move |lit| {
        step_contents(lit)
            .child(icon(Lucide::Wrench).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().flex_none().child(label))
            .child(div().min_w_0().truncate().font_family(font.clone()).text_size(px(13.)).child(name.clone()))
            .into_any_element()
    });
    let body = (fold.height > 0. && !tool.output.trim().is_empty()).then(|| {
        let mut text = memory_empty_result(tool).unwrap_or_else(|| tool.output.clone());
        if let Some((server, "run_script", args)) = mcp_identity(tool)
            && computer_server(server)
            && let Some(code) = args["code"].as_str()
        {
            text = format!("JavaScript\n{code}\n\n执行结果\n{text}");
        }
        let contents: SharedString = text.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n").into();
        let content = div().font_family(mono(cx)).text_size(px(12.5)).line_height(relative(1.75))
            .text_color(color(theme::MUTED)).child(contents.clone());
        let region = TimelineScroll::item(session, ("tool-output", id), "工具输出", OUTPUT_HEIGHT, content);
        fold.output(region, contents, 12.5, COMMAND_LINE_HEIGHT, Some(mono(cx)))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

/// `(agent, task)` when `tool` is the main agent calling one of the user's agents.
fn crew_call(tool: &Tool) -> Option<(String, String)> {
    let (server, method, args) = mcp_identity(tool)?;
    if !matches!(server, "dolina-crew" | "dolina_crew") || method != "call_agent" { return None; }
    Some((args["name"].as_str()?.trim().to_owned(), args["task"].as_str().unwrap_or_default().trim().to_owned()))
}

/// 主 Agent 自动调用: one call as a `.ca-step`, numbered when the same agent is called again.
#[allow(clippy::too_many_arguments)]
fn crew_step(session: &Entity<Session>, item: &Item, tool: &Tool, name: &str, task: &str, fold: Fold, window: &mut Window, cx: &App) -> AnyElement {
    let id = item.id;
    let open = item.expanded;
    let round = 1 + session.read(cx).items.iter().take_while(|other| other.id != id)
        .filter(|other| matches!(&other.kind, ItemKind::Tool(other) if crew_call(other).is_some_and(|(other, _)| other == name))).count();
    let role = crate::workspace::Workspace::crew_role_named(name, cx);
    let running = matches!(tool.status, ToolStatus::Running | ToolStatus::Pending);
    let failed = matches!(tool.status, ToolStatus::Failed | ToolStatus::Denied | ToolStatus::Stopped);
    let timing = if running {
        if !cx.reduce_motion() { window.request_animation_frame(); }
        item.born.map_or_else(|| "运行中".into(), |born| format_ms(born.elapsed().as_millis() as u64))
    } else {
        match tool.status {
            ToolStatus::Done => tool.duration_ms.map_or("✓ 已完成".into(), |ms| format!("✓ {}", format_ms(ms))),
            ToolStatus::Denied => "已拒绝".into(),
            ToolStatus::Stopped => "已停止".into(),
            ToolStatus::AwaitingApproval => "待审批".into(),
            _ => "出错".into(),
        }
    };
    let shade = match tool.status {
        ToolStatus::Done => theme::GREEN,
        ToolStatus::AwaitingApproval => theme::ACCENT_TEXT,
        _ if failed => theme::RED,
        _ => theme::FAINT,
    };
    let about = if round > 1 { format!("第 {round} 次 · 复查") } else { role.as_ref().map(|role| role.desc.clone()).unwrap_or_default() };
    let shown = name.to_owned();
    let label = move |lit| h_flex().gap(px(8.)).min_w_0()
        .child(div().flex_none().max_w(relative(0.8)).truncate().text_color(step_tint(lit, theme::TEXT_2)).child(shown.clone()))
        .child(div().min_w_0().whitespace_nowrap().text_ellipsis().text_size(px(12.5)).text_color(step_tint(lit, theme::FAINT)).child(about.clone()))
        .into_any_element();
    let keyboard = session.clone();
    let head = step_head(("crew-call-step", id)).aria_expanded(open).aria_label(format!("{name} · {timing}")).on_click(toggle(session, id))
        .on_key_down(move |event, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                keyboard.update(cx, |state, cx| state.toggle_expanded(id, cx));
            }
        })
        .child(crate::workspace::crew_role_mark(role.as_ref()))
        .child(div().min_w_0().child(if running { running_line(("crew-call-sweep", id), label) } else { label(false) }))
        .child(div().flex_none().text_size(px(12.5)).text_color(color(shade)).child(timing))
        .child(chevron(true, fold.angle));
    let body = (fold.height > 0.).then(|| {
        let source = crate::crew::call::recall(name, task).or_else(|| role.as_ref().map(|role| role.revision_name())).unwrap_or_else(|| name.to_owned());
        let foot: SharedString = format!("主 Agent 自动调用 · {source}").into();
        let result: SharedString = tool.output.trim().lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n").into();
        let task: SharedString = task.to_owned().into();
        let content = div()
            .child(div().w_full().text_size(px(13.)).line_height(px(20.8)).text_color(color(theme::MUTED)).child(task.clone()))
            .when(!result.is_empty(), |body| body.child(div().w_full().mt(px(6.)).text_size(px(13.5)).line_height(px(22.3))
                .text_color(color(if failed { theme::RED } else { theme::TEXT_2 })).child(result.clone())));
        let body = step_body(vec![
            TimelineScroll::item(session, ("crew-output", id), "智能体调用详情", OUTPUT_HEIGHT, content).into_any_element(),
            div().w_full().mt(px(8.)).text_size(px(12.)).line_height(px(19.2)).text_color(color(theme::FAINT)).child(foot.clone()).into_any_element(),
        ]);
        fold.body(body, Rc::new(move |width, window, style| {
            let width = width - px(25.);
            let rows = |text: &SharedString, size: f32| if text.is_empty() { 0. } else { wrapped_rows(window, style, text, px(size), width - px(10.)) as f32 };
            let answer = if result.is_empty() { 0. } else { 6. + rows(&result, 13.5) * 22.3 };
            px(14. + (rows(&task, 13.) * 20.8 + answer).min(OUTPUT_HEIGHT) + 8. + wrapped_rows(window, style, &foot, px(12.), width) as f32 * 19.2)
        }))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn subagent_step(session: &Entity<Session>, item: &Item, tool: &Tool, name: &str, fold: Fold, window: &mut Window, cx: &App) -> AnyElement {
    use crate::extensions::settings::claude_ui::mark;
    let meta = &tool.input["dolina_subagent"];
    let (namespace, name) = name.split_once(':').unwrap_or(("", name));
    let name = name.to_owned();
    let description = meta["description"].as_str().unwrap_or_else(|| tool.input["description"].as_str().unwrap_or("")).to_owned();
    let tint = meta["color"].as_str().map(str::to_owned);
    let plugin = meta["plugin"].as_str().unwrap_or(namespace);
    let running = tool.status == ToolStatus::Running;
    let id = item.id;
    let open = item.expanded;
    let timing = if running {
        if !cx.reduce_motion() { window.request_animation_frame(); }
        let elapsed = if session.read(cx).agent == AgentKind::OpenCode {
            tool.input["dolina_subagent_started_at"].as_u64().map(|started| agent_core::now_ms().saturating_sub(started))
        } else {
            item.born.map(|born| born.elapsed().as_millis() as u64)
        };
        elapsed.map_or_else(|| "运行中".into(), |ms| format!("运行中 · {}", format_ms(ms)))
    } else {
        match tool.status {
            ToolStatus::Done => tool.duration_ms.map_or("✓ 已完成".into(), |ms| format!("✓ {}", format_ms(ms))),
            ToolStatus::Failed => "出错".into(),
            ToolStatus::Denied => "已拒绝".into(),
            ToolStatus::Stopped => "已停止".into(),
            ToolStatus::AwaitingApproval => "待审批".into(),
            _ => "等待运行".into(),
        }
    };
    let status = match tool.status { ToolStatus::Done => theme::GREEN, ToolStatus::Failed => theme::RED, ToolStatus::AwaitingApproval => theme::ACCENT_TEXT, _ => theme::MUTED };
    let agent = mark(&name, &description, tint.as_deref(), true);
    let accessible_label = format!("{name} · {timing}");
    let label = move |lit| h_flex().gap(px(8.)).min_w_0()
        .child(div().flex_none().max_w(relative(0.8)).truncate().text_color(step_tint(lit, theme::TEXT_2)).child(name.clone()))
        .child(div().min_w_0().whitespace_nowrap().text_ellipsis().text_size(px(12.5)).text_color(step_tint(lit, theme::FAINT)).child(description.clone()))
        .into_any_element();
    let keyboard = session.clone();
    let head = step_head(("subagent-step", id)).aria_expanded(open).aria_label(accessible_label).on_click(toggle(session, id))
        .on_key_down(move |event, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                keyboard.update(cx, |state, cx| state.toggle_expanded(id, cx));
            }
        })
        .child(agent).child(div().min_w_0().child(if running { running_line(("subagent-sweep", id), label) } else { label(false) }))
        .child(div().flex_none().text_size(px(12.5)).text_color(color(status)).child(timing))
        .child(chevron(true, fold.angle));
    let body = (fold.height > 0.).then(|| {
        let task = tool.input["prompt"].as_str().unwrap_or_default().lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n");
        let result = tool.output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n");
        let engine = session.read(cx).descriptor().label;
        let source = if plugin.is_empty() { engine.to_owned() } else { format!("{plugin} · {engine}") };
        let line = |text: String, shade| div().w_full().text_size(px(13.)).line_height(px(21.)).text_color(color(shade)).child(text);
        let lines = [(task, theme::MUTED), (result, if tool.status == ToolStatus::Failed { theme::RED } else { theme::TEXT_2 })];
        let measured = lines.iter().map(|(text, _)| text.as_str()).filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
        let source: SharedString = source.into();
        let measured: SharedString = measured.into();
        let content = div().children(lines.into_iter().filter(|(text, _)| !text.is_empty())
            .map(|(text, shade)| line(text, shade)));
        let body = step_body(vec![
            TimelineScroll::item(session, ("subagent-output", id), "智能体调用详情", OUTPUT_HEIGHT, content).into_any_element(),
            line(source.to_string(), theme::FAINT).into_any_element(),
        ]);
        fold.body(body, Rc::new(move |width, window, style| {
            let rows = |text: &SharedString, inset| wrapped_rows(window, style, text, px(13.), width - px(inset)) as f32;
            let height = if measured.is_empty() { 0. } else { (rows(&measured, 35.) * 21.).min(OUTPUT_HEIGHT) };
            px(14. + height + rows(&source, 25.) * 21.)
        }))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

const IMAGE_THUMB: (f32, f32) = (120., 72.);

fn thumbnail_size(width: u32, height: u32) -> (f32, f32) {
    let ratio = width.max(1) as f32 / height.max(1) as f32;
    let width = IMAGE_THUMB.1 * ratio;
    if width <= IMAGE_THUMB.0 {
        (width, IMAGE_THUMB.1)
    } else {
        (IMAGE_THUMB.0, IMAGE_THUMB.0 / ratio)
    }
}

fn tool_with_images(
    session: &Entity<Session>, id: u64, tool: &Tool, expand: StepLayout,
    panel: Option<(bool, Instant)>, fold: Fold, window: &mut Window, cx: &App,
) -> AnyElement {
    if !crate::extensions::images::has_records(&tool.output) {
        return tool_row(session, id, tool, expand, step_kind(&tool.name), &[tool], fold, window, cx);
    }
    let (clean, origin, paths) = crate::extensions::images::extract(&crate::extensions::root(), &tool.output);
    let mut tool = tool.clone();
    tool.output = clean;
    if let Some(origin) = origin {
        let (open, changed) = panel.map_or((false, None), |(open, at)| (open, Some(at)));
        let images = image_step(session, id, origin, &paths, open, Fold::new(open, changed, cx.reduce_motion()));
        if origin == crate::extensions::images::Origin::Read && tool.status == ToolStatus::Done
            && mcp_identity(&tool).is_some_and(|(server, name, _)| image_server(server) && name == "view_image")
        {
            return images;
        }
        let step = tool_row(session, id, &tool, expand, step_kind(&tool.name), &[&tool], fold, window, cx);
        return v_flex().w_full().gap(px(8.)).child(step).child(images).into_any_element();
    }
    tool_row(session, id, &tool, expand, step_kind(&tool.name), &[&tool], fold, window, cx)
}

fn image_step(session: &Entity<Session>, id: u64, origin: crate::extensions::images::Origin,
    paths: &[std::path::PathBuf], open: bool, fold: Fold) -> AnyElement {
    let pointer = session.clone();
    let label = origin.label(paths.len());
    let head = disclosure(("image-step", id), move |header, alpha| {
        header.aria_expanded(open)
            .on_click(move |_, _, cx| pointer.update(cx, |state, cx| state.toggle_images(id, cx)))
            .child(icon(Lucide::Image).size(px(16.)).text_color(color(theme::FAINT)))
            .child(label)
            .child(disclosure_chevron(fold.angle, alpha))
    });
    let body = (fold.height > 0.).then(|| {
        fold.body(step_body(vec![image_strip(id, paths)]), Rc::new(|_, _, _| px(14. + IMAGE_THUMB.1)))
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn image_strip(id: u64, images: &[std::path::PathBuf]) -> AnyElement {
    h_flex().id(("image-strip", id)).w_full().min_w_0().h(px(IMAGE_THUMB.1)).items_center().gap(px(8.)).overflow_x_scroll()
        .children(images.iter().enumerate().map(|(index, path)| {
                let (width, height) = crate::extensions::images::dimensions(path)
                    .map_or((IMAGE_THUMB.1, IMAGE_THUMB.1), |(width, height)| thumbnail_size(width, height));
                let bounds = gpui_kit::ScrollHandle::new();
                let (pointer, keyboard) = (bounds.clone(), bounds.clone());
                let (gallery, keyboard_gallery) = (images.to_vec(), images.to_vec());
                div()
                    .id(ElementId::NamedInteger(format!("tool-image-{id}").into(), index as u64))
                    .test_support()
                    .role(Role::Button)
                    .tab_index(0)
                    .aria_label(format!("预览图像 {}", index + 1))
                    .track_scroll(&bounds)
                    .cursor_pointer()
                    .flex_none()
                    .relative()
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(gpui_kit::rgb(0x0d0d0e))
                    .border_1()
                    .border_color(color(theme::LINE))
                    .hover(|tile| tile.border_color(color(theme::TEXT_2)))
                    .focus_visible(|tile| tile.border_color(color(theme::ACCENT)))
                    .child(crate::attachments::preview_media(Some(path.clone().into()), gpui_kit::ObjectFit::Contain))
                    .on_click(move |_, window, cx| {
                        crate::attachments::preview_paths(gallery.clone(), index, pointer.bounds(), window, cx)
                    })
                    .on_key_down(move |event, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            crate::attachments::preview_paths(keyboard_gallery.clone(), index, keyboard.bounds(), window, cx);
                        }
                    })
            }))
        .into_any_element()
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

fn seconds(duration: Duration) -> String {
    let ms = duration.as_millis() as u64;
    if ms < 10_000 { format!("{:.1} 秒", ms as f64 / 1000.) } else { format_ms(ms) }
}

pub(crate) fn live_status(id: impl Into<ElementId>, text: impl Into<SharedString>) -> AnyElement {
    h_flex().id(id).test_support()
        .h(px(22.)).gap(px(9.)).text_size(px(14.)).text_color(color(theme::FAINT))
        .child(icon(Lucide::Clock).size(px(14.)))
        .child(running_label("status-sweep", text))
        .into_any_element()
}

fn turn_tail(session: &Entity<Session>, tail: crate::session::TurnTail, recall: Option<(String, AnyElement)>, cx: &App) -> AnyElement {
    let detail = match tail {
        crate::session::TurnTail::Live { label, elapsed } => {
            let text = match elapsed {
                Some(elapsed) if elapsed >= Duration::from_secs(1) => format!("{label} · {}", format_ms(elapsed.as_millis() as u64)),
                _ => label,
            };
            return live_status("turn-wait", text);
        }
        crate::session::TurnTail::Done(detail) => detail,
    };
    let summary = detail.summary;
    let failed = detail.tools.iter().filter(|tool| matches!(tool.status, ToolStatus::Failed | ToolStatus::Denied)).count();
    let mut parts = vec![format!("用时 {}", seconds(summary.total))];
    if !detail.tools.is_empty() { parts.push(format!("{} 次工具调用", detail.tools.len())); }
    if failed > 0 { parts.push(format!("{failed} 次失败")); }
    if let Some((counts, _)) = &recall { parts.push(counts.clone()); }
    let fold = Fold::new(detail.open, detail.toggled, cx.reduce_motion());
    let user = detail.user;
    let target = session.clone();
    let key = session.clone();
    let label = parts.join(" · ");
    let head = step_head(("turn-detail", user))
        .text_size(px(13.)).text_color(color(theme::FAINT))
        .aria_label(label.clone()).aria_expanded(detail.open)
        .on_click(move |_, _, cx| target.update(cx, |s, cx| s.toggle_turn_detail(user, cx)))
        .on_key_down(move |event, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                key.update(cx, |s, cx| s.toggle_turn_detail(user, cx));
                cx.stop_propagation();
            }
        })
        .child(icon(Lucide::Clock).size(px(14.)))
        .child(div().min_w_0().truncate().child(label))
        .child(chevron(true, fold.angle));
    if fold.height == 0. { return head.into_any_element(); }
    let mut lines = Vec::new();
    let sent = detail.sent_at.and_then(|at| chrono::DateTime::from_timestamp_millis(i64::try_from(at).ok()?))
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M:%S ").to_string()).unwrap_or_default();
    lines.push(if detail.attachments.is_empty() { format!("{sent}发出消息") }
        else { format!("{sent}发出消息，附带 {}（随消息一起发给 Agent）", detail.attachments.iter().map(|name| format!("「{name}」")).collect::<String>()) });
    if let Some(first) = summary.first_token { lines.push(format!("等了 {} 收到模型的第一个字", seconds(first))); }
    let mut usage = Vec::new();
    if summary.input > 0 {
        usage.push(match summary.cache_hit {
            Some(hit) => format!("输入 {}（缓存命中 {hit:.0}%）", crate::pane::format_tokens(summary.input)),
            None => format!("输入 {}", crate::pane::format_tokens(summary.input)),
        });
    }
    if summary.output > 0 { usage.push(format!("输出 {}", crate::pane::format_tokens(summary.output))); }
    if let Some(rate) = summary.tokens_per_second { usage.push(format!("{rate:.0} tok/s")); }
    if !usage.is_empty() { lines.push(usage.join(" · ")); }
    let intro: SharedString = lines.join("\n").into();
    lines.clear();
    if detail.tools.is_empty() {
        lines.push("未调用工具".into());
    } else {
        for tool in &detail.tools {
            let status = match tool.status {
                ToolStatus::Done => "完成",
                ToolStatus::Failed => "失败",
                ToolStatus::Denied => "已拒绝",
                ToolStatus::Stopped => "已停止",
                _ => "未完成",
            };
            let took = tool.duration_ms.map(|ms| format!(" · {}", seconds(Duration::from_millis(ms)))).unwrap_or_default();
            lines.push(format!("{} · {status}{took}", tool.title));
        }
    }
    if detail.thoughts + detail.replies > 0 {
        lines.push(format!("思考 {} 段 · 回复 {} 段", detail.thoughts, detail.replies));
    }
    // Keep the disclosure outside one scroll region for the entire turn.
    // step_body adds two pixels of padding on either side of the viewport.
    const VIEWPORT: f32 = 136. - 4.;
    const LINE_HEIGHT: f32 = 12.5 * 1.7;
    let many = lines.len() as f32 * LINE_HEIGHT >= VIEWPORT;
    let tool_lines: SharedString = lines.join("\n").into();
    let text = || div().text_size(px(12.5)).line_height(px(LINE_HEIGHT)).text_color(color(theme::MUTED));
    let mut rows = vec![text().child(intro.clone()).into_any_element()];
    let recall_height = if let Some((_, panel)) = recall {
        rows.push(panel);
        24.
    } else { 0. };
    rows.push(text().child(tool_lines.clone()).into_any_element());
    let region = TimelineScroll::item(session, ("turn-stats", user), "执行详情", VIEWPORT, div().children(rows));
    let body = fold.body(step_body(vec![region.into_any_element()]), Rc::new(move |width, window, style| {
        if many { return px(14. + VIEWPORT); }
        let height = |value: &SharedString| LINE_HEIGHT *
            wrapped_rows(window, style, value, px(12.5), width - px(35.)) as f32;
        px(14. + (height(&intro) + recall_height + height(&tool_lines)).min(VIEWPORT))
    }));
    v_flex().w_full().child(head).child(body).into_any_element()
}

/// Reasoning summaries arrive as Markdown; the fold shows them as plain text.
pub(crate) fn plain_reasoning(text: &str) -> String {
    text.trim().lines()
        .map(|line| line.trim_start_matches('#').trim_start_matches(' ').replace("**", "").replace("__", ""))
        .collect::<Vec<_>>().join("\n")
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
    let head = tool_disclosure("thinking", session, id, expanded, move |header, alpha| {
        header.child(icon(Lucide::Sparkle).size(px(16.)).text_color(color(theme::FAINT)))
            .child(div().flex_none().child("思考过程"))
            .child(disclosure_chevron(fold.angle, alpha))
    });
    let body = (fold.height > 0.).then(|| {
        let text: SharedString = plain_reasoning(text).into();
        let content = div().text_size(px(13.)).line_height(relative(1.7)).text_color(color(theme::MUTED)).child(text.clone());
        let region = TimelineScroll::item(session, ("thinking-output", id), "思考过程", OUTPUT_HEIGHT, content);
        fold.output(region, text, 13., 13. * 1.7, None)
    });
    v_flex().w_full().child(head).children(body).into_any_element()
}

fn notice(text: SharedString, level: Level) -> AnyElement {
    let hook_failed = level == Level::Warning && text.starts_with("发送前钩子出错，");
    let failed = level == Level::Warning && text.starts_with("压缩没有完成：") || hook_failed;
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
        return h_flex().gap(px(8.)).min_h(px(20.)).line_height(px(20.)).text_color(color(tint)).text_size(px(if hook_failed { 12.5 } else { 14. }))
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

#[cfg(all(test, feature = "ui-test"))]
mod disclosure_tests {
    use super::*;
    use gpui_kit::{Context, Render, TestAppContext, test::TestWindowExt as _};

    struct Rows;

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex().mt(px(10.)).children([0usize, 1].map(|i| {
                disclosure(("row", i), move |header, alpha| {
                    header.child(div().min_w_0().truncate().child("long command ".repeat(12)))
                        .child(div().id(("timing", i)).test_support().opacity(alpha).flex_none().child("1.2 秒"))
                        .child(disclosure_chevron(0., alpha))
                })
            }))
        }
    }

    #[gpui_kit::test]
    fn step_disclosure_follows_pointer_and_keyboard_without_reflow(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.set_reduce_motion(true);
        });
        let window = cx.open_window(size(px(320.), px(120.)), |_, _| Rows);
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            let times = |w: &Window| [0usize, 1].map(|i| w.find(("timing", i)).visible());
            window.render_frame(cx);
            let bounds = window.find(("timing", 0usize)).bounds();
            assert_eq!(times(window), [false, false]);
            window.hover(("row", 0usize), cx);
            window.render_frame(cx);
            assert_eq!(times(window), [true, false]);
            assert_eq!(window.find(("timing", 0usize)).bounds(), bounds);
            window.hover(("row", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(times(window), [false, true]);
            window.simulate_mouse_move(gpui_kit::point(px(10.), px(100.)), cx);
            window.render_frame(cx);
            assert_eq!(times(window), [false, false]);
            window.press("tab", cx);
            if window.find(("row", 0usize)).focused() != Some(true) {
                window.focus_next(cx);
                window.render_frame(cx);
            }
            assert_eq!(window.find(("row", 0usize)).focused(), Some(true));
            assert_eq!(times(window), [true, false]);
        }).unwrap();
    }
}

#[cfg(test)]
mod reasoning_tests {
    #[test]
    fn command_timing_keeps_short_durations_distinct() {
        assert_eq!(super::command_duration(82), "82 毫秒");
        assert_eq!(super::command_duration(1200), "1.2 秒");
        assert_eq!(super::command_duration(3000), "3 秒");
        assert_eq!(super::command_duration(61000), "1 分 1 秒");
    }

    #[test]
    fn cached_card_policies_follow_scope_and_never_pin_large_reports() {
        use super::{CardCache, CardDisplay::*};
        use std::path::Path;
        let mut cache = CardCache::default();
        let a = Path::new("a");
        let b = Path::new("b");
        assert_eq!(cache.resolve(a, 5, || Replace), Replace);
        assert_eq!(cache.resolve(a, 5, || Replace), Replace);
        assert_eq!(cache.resolve(b, 5, || Append), Append);
        cache.clear();
        assert_eq!(cache.resolve(b, 5, || Covered), Covered);
        let _ = cache.resolve(b, 6, || Group("a".repeat(4097)));
        assert!(!cache.rows.contains_key(&6));
        for row in 0..2000 {
            cache.resolve(b, row, || Replace);
        }
        assert!(cache.rows.len() <= 1024);
    }

    #[test]
    fn thumbnail_frame_fits_without_changing_the_ratio() {
        assert_eq!(super::thumbnail_size(1024, 1024), (72., 72.));
        assert_eq!(super::thumbnail_size(360, 240), (108., 72.));
        assert_eq!(super::thumbnail_size(100, 200), (36., 72.));
        assert_eq!(super::thumbnail_size(400, 100), (120., 30.));
    }

    #[test]
    fn reasoning_summary_drops_markdown_markers() {
        assert_eq!(super::plain_reasoning("**Reading the attachment**\n\n## Plan\nCheck __both__ files"),
            "Reading the attachment\n\nPlan\nCheck both files");
    }

    #[test]
    fn service_cards_receive_normalized_calls_without_tool_envelopes() {
        use agent_core::{Tool, ToolStatus};
        use serde_json::json;
        let mut tool = Tool {
            call_id: "start".into(), name: "mcp__example__begin".into(),
            input: json!({"id":1}), output: "response".into(),
            status: ToolStatus::Done, duration_ms: None, kind: None, locations: vec![],
            diffs: vec![], approval_request: None, approval_prompt: None, approval: None,
        };
        let (server, call) = super::service_call(&tool).unwrap();
        assert_eq!((server, call.method, call.output), ("example", "begin", "response"));
        assert_eq!(call.args, &json!({"id":1}));
        assert_eq!(call.state, super::CallState::Done);
        let receipt = r#"{"sessionId":"sample"}"#;
        let raw = format!("{receipt}\n[Dolina image] tool {}.jpg", "a".repeat(64));
        tool.output = raw.clone();
        assert_eq!(super::service_call(&tool).unwrap().1.output, receipt);
        tool.name = "mcpToolCall".into();
        tool.input = json!({"server":"next","tool":"lookup","arguments":{"id":2}});
        assert_eq!(super::service_call(&tool).unwrap().1.output, receipt);
        assert_eq!(tool.output, raw);
        tool.status = ToolStatus::Denied;
        let (server, call) = super::service_call(&tool).unwrap();
        assert_eq!((server, call.method), ("next", "lookup"));
        assert_eq!(call.args, &json!({"id":2}));
        assert_eq!(call.state, super::CallState::Failed);
    }

    #[test]
    fn memory_calls_describe_filters_and_keep_the_original_payload() {
        use serde_json::json;
        let mut tool = agent_core::Tool {
            call_id: String::new(), name: "mcp__dolina_memory__memory_search".into(),
            input: json!({"scope":"project","tags":["project-lesson"]}),
            output: "Nothing is remembered here yet. (looked in: project /tmp/fixture)".into(),
            status: agent_core::ToolStatus::Done, duration_ms: None, kind: None, locations: vec![], diffs: vec![],
            approval_request: None, approval_prompt: None, approval: None,
        };
        assert_eq!(super::mcp_title(&tool).unwrap().1, "按标签查看项目记忆");
        assert_eq!(super::memory_empty_result(&tool).unwrap(), "没有符合条件的项目记忆。");
        assert!(tool.output.contains("/tmp/fixture"));
        for (args, title) in [
            (json!({"scope":"global","query":"   "}), "查看全局记忆"),
            (json!({"scope":"project","kind":"rule"}), "按类型查看项目记忆"),
            (json!({"query":" 签名 ","tags":["dev"]}), "搜索「签名」"),
            (json!({}), "查看记忆"),
        ] {
            tool.name = "mcpToolCall".into();
            tool.input = json!({"server":"dolina-memory","tool":"memory_search","arguments":args});
            assert_eq!(super::mcp_title(&tool).unwrap().1, title);
        }
        tool.output = "[m1] some real memory".into();
        assert!(super::memory_empty_result(&tool).is_none());
    }

    #[test]
    fn computer_calls_read_as_actions() {
        let tool = |name: &str, input: serde_json::Value| agent_core::Tool {
            call_id: String::new(), name: format!("mcp__dolina-computer__{name}"), input, output: String::new(),
            status: agent_core::ToolStatus::Done, duration_ms: None, kind: None, locations: vec![], diffs: vec![],
            approval_request: None, approval_prompt: None, approval: None,
        };
        assert_eq!(super::mcp_title(&tool("get_app_state", serde_json::json!({"app":"微信"}))),
            Some(("电脑控制".into(), "读取 微信".into())));
        assert_eq!(super::mcp_title(&tool("press_key", serde_json::json!({"key":"cmd+f"}))),
            Some(("电脑控制".into(), "按键「cmd+f」".into())));
        let mut script = tool("run_script", serde_json::json!({"title":"计算 12+7"}));
        script.name = "mcp__dolina_computer__run_script".into();
        assert_eq!(super::mcp_title(&script), Some(("电脑控制".into(), "计算 12+7".into())));
        let mut click = tool("click", serde_json::json!({"app":"Dolina 验收实例","element_token":"s00000003:6"}));
        assert_eq!(super::mcp_title(&click), Some(("电脑控制".into(), "点击 Dolina 验收实例".into())));
        click.output = "Sent, effect not verified: Performed AXPress on [6] AXButton \"设置\".".into();
        assert_eq!(super::mcp_title(&click), Some(("电脑控制".into(), "点击「设置」".into())));
        click.output = r#"[{"type":"text","text":"Performed AXPress on [11] AXButton \"MCP 服务\"."}]"#.into();
        assert_eq!(super::mcp_title(&click), Some(("电脑控制".into(), "点击「MCP 服务」".into())));
        click.output = "Performed AXPress on [17] AXButton [actions=[press]].".into();
        assert_eq!(super::mcp_title(&click), Some(("电脑控制".into(), "点击 Dolina 验收实例".into())));
    }
}
