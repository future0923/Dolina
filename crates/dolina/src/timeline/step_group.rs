//! A run of quiet tool calls drawn as one line (design: #step-group-live,
//! #step-group-done). While the run works, the line shows the newest
//! reasoning or tool activity; once done, it counts the calls by kind.
//! Opening it lists the calls; a command opens once more into a panel.
//! Reasoning written next to the calls belongs to the group and is listed
//! in place, folded as 「思考过程」.
//!
//! Groups are worked out here, while drawing. The head row draws the group
//! and keeps its row id; the other rows draw nothing.

use super::*;
use super::step_plan::{self, Member, Slot, Span, Tally};
use agent_core::ToolKind;

/// The group row `index` belongs to, if any.
pub(crate) fn locate(session: &Session, index: usize) -> Option<Span> {
    step_plan::span(session.items.len(), index, |at| slot(session, at))
}

/// What row `index` means for grouping.
pub(crate) fn slot(session: &Session, index: usize) -> Slot {
    let Some(item) = session.items.get(index) else { return Slot::Cut };
    if session.failure_at(item.id).is_some() || session.handoff_at(item.id).is_some() {
        return Slot::Cut;
    }
    match &item.kind {
        ItemKind::Reasoning { text, .. } if text.trim().is_empty() => Slot::Quiet,
        ItemKind::Reasoning { .. } => Slot::Thought,
        ItemKind::Assistant { text, .. } if text.trim().is_empty() => Slot::Quiet,
        // A call an earlier plugin card already shows draws nothing, so it must not split a group.
        ItemKind::Tool(tool) if mcp_identity(tool).is_some()
            && card_display(session.project(), &session.items, index) == CardDisplay::Covered => Slot::Quiet,
        ItemKind::Tool(tool) => match classify(session, index, item, tool) {
            Some(Call { kind, closing: true, .. }) => Slot::Closing(kind),
            Some(Call { kind, .. }) => Slot::Member(kind),
            None => Slot::Cut,
        },
        _ => Slot::Cut,
    }
}

fn subagent(tool: &Tool) -> bool {
    tool.input["dolina_subagent"]["name"].is_string()
        || matches!(tool.name.as_str(), "Agent" | "Task") && tool.input["subagent_type"].is_string()
}

/// Codex's image viewer draws a thumbnail panel when the files are on disk.
fn image_panel(tool: &Tool) -> bool {
    tool.name == "view_image" && mcp_identity(tool).is_none()
        && tool.input["paths"].as_array().is_some_and(|paths| paths.iter()
            .filter_map(Value::as_str).any(|path| std::path::Path::new(path).is_file()))
}

/// A tool row that may sit in a group.
#[derive(Clone, Copy)]
struct Call {
    kind: Member,
    /// Its plugin card is drawn after the group, which ends here.
    closing: bool,
    /// How an approval already given was settled, shown on the call's line.
    note: Option<&'static str>,
}

/// How a decided approval reads inside a group. None keeps the approval on
/// its own row: still waiting, refused, or with a control such as 撤回授权 or 管理.
fn approval(session: &Session, item: &Item, tool: &Tool) -> Option<Option<&'static str>> {
    use crate::extensions::approval::Outcome;
    use crate::session::McpState;
    if matches!(tool.status, ToolStatus::AwaitingApproval | ToolStatus::Denied) {
        return None;
    }
    if let Some((_, active, _)) = session.grant_line(item.id) {
        return (!active).then_some(Some("已允许"));
    }
    if let Some(call) = session.mcp_call(&tool.call_id) {
        return match call.state {
            McpState::Waiting(_) | McpState::Decided(Outcome::Denied) => None,
            McpState::Decided(Outcome::Project | Outcome::Auto) if call.app.is_none() => None,
            McpState::Decided(_) => Some(Some("已允许")),
        };
    }
    match &tool.approval {
        None => Some(None),
        Some(ApprovalOutcome::Allowed { edited: Some(_), .. }) => Some(Some("已允许修改后的命令")),
        Some(ApprovalOutcome::Allowed { .. }) => Some(Some("已允许")),
        Some(_) => None,
    }
}

/// What a tool row is to a group, or None when it keeps its own row:
/// pending or refused approvals, questions, image panels, cards that replace
/// their call, subagents and watched commands.
fn classify(session: &Session, index: usize, item: &Item, tool: &Tool) -> Option<Call> {
    if item.watch.is_some()
        || answered_question(tool).is_some()
        || crew_call(tool).is_some()
        || subagents::team_call(item).is_some()
        || subagent(tool)
        || crate::extensions::images::has_records(&tool.output)
        || image_panel(tool)
    {
        return None;
    }
    let note = approval(session, item, tool)?;
    if let Some((server, name, _)) = mcp_identity(tool) {
        let closing = match card_display(session.project(), &session.items, index) {
            CardDisplay::Default => false,
            CardDisplay::Append => true,
            CardDisplay::Group(_) | CardDisplay::Replace | CardDisplay::Covered => return None,
        };
        let kind = if name == "view_image" && image_server(server) { Member::Image } else { Member::Mcp };
        return Some(Call { kind, closing, note });
    }
    let kind = match tool.name.as_str() {
        "bash" => Member::Run,
        "read" | "grep" | "find" | "ls" | "Glob" | "Grep" | "LS" => Member::Browse,
        "edit" | "write" | "fileChange" => Member::Edit,
        "webSearch" | "WebSearch" | "WebFetch" | "webfetch" | "web_search" | "web_fetch" => Member::Web,
        "view_image" => Member::Image,
        _ => match tool.kind? {
            ToolKind::Execute => Member::Run,
            ToolKind::Read | ToolKind::Search => Member::Browse,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Member::Edit,
            ToolKind::Fetch => Member::Web,
            ToolKind::Think | ToolKind::Other => return None,
        },
    };
    Some(Call { kind, closing: false, note })
}

/// The file a read or edit is about.
fn member_path(tool: &Tool) -> String {
    ["path", "file_path", "filePath"].iter().find_map(|key| tool.input[*key].as_str())
        .or_else(|| tool.input["paths"].get(0).and_then(Value::as_str))
        .map(str::to_owned)
        .or_else(|| tool.locations.first().map(|location| location.path.to_string_lossy().into_owned()))
        .or_else(|| tool.diffs.first().map(|diff| diff.path.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn plain_read(tool: &Tool) -> bool {
    tool.name == "read" || tool.name != "ls" && tool.kind == Some(ToolKind::Read)
}

/// Lines added and removed, including Codex's unified diffs.
fn member_counts(tool: &Tool) -> (usize, usize) {
    if tool.name != "fileChange" { return edit_counts(tool); }
    tool.output.lines().fold((0, 0), |(added, removed), line| {
        if line.starts_with("+++") || line.starts_with("---") { (added, removed) }
        else if line.starts_with('+') { (added + 1, removed) }
        else if line.starts_with('-') { (added, removed + 1) }
        else { (added, removed) }
    })
}

struct Row<'a> {
    item: &'a Item,
    tool: &'a Tool,
    kind: Member,
    note: Option<&'static str>,
}

fn rows(state: &Session, span: Span) -> Vec<Row<'_>> {
    (span.head..=span.end).filter_map(|index| {
        let item = &state.items[index];
        let ItemKind::Tool(tool) = &item.kind else { return None };
        let call = classify(state, index, item, tool)?;
        Some(Row { item, tool, kind: call.kind, note: call.note })
    }).collect()
}

/// The newest reasoning written after the last call, as plain text.
fn trailing_reasoning(state: &Session, span: Span, last_member: usize) -> Option<String> {
    (last_member + 1..=span.end).rev().find_map(|index| match &state.items[index].kind {
        ItemKind::Reasoning { text, .. } if !text.trim().is_empty() => Some(plain_reasoning(text)),
        _ => None,
    })
}

/// What the head says while the group runs.
pub(crate) fn live_text(state: &Session, span: Span) -> String {
    let members = rows(state, span);
    let last = members.last().and_then(|row| state.index_of(row.item.id)).unwrap_or(span.head);
    let reasoning = trailing_reasoning(state, span, last);
    let activity = members.iter().rev()
        .find(|row| matches!(row.tool.status, ToolStatus::Running | ToolStatus::Pending))
        .or(members.last())
        .map(|row| tool_activity(row.tool));
    step_plan::live_line(reasoning.as_deref(), activity.as_deref())
}

fn running(state: &Session, span: Span, members: &[Row]) -> bool {
    members.iter().any(|row| matches!(row.tool.status, ToolStatus::Running | ToolStatus::Pending))
        || state.is_running() && span.end + 1 == state.items.len()
}

/// The finished head text and the number of failed calls.
pub(crate) fn summary(state: &Session, span: Span) -> (String, usize) {
    let tallies: Vec<Tally> = rows(state, span).iter().map(|row| Tally {
        kind: row.kind,
        read: plain_read(row.tool),
        path: matches!(row.kind, Member::Browse | Member::Edit).then(|| member_path(row.tool)),
        failed: row.tool.status == ToolStatus::Failed,
    }).collect();
    step_plan::counts(&tallies)
}

/// The group drawn on its head row.
pub(super) fn row(session: &Entity<Session>, span: Span, window: &mut Window, cx: &mut App) -> AnyElement {
    let card = closing_card(session, span, window, cx);
    let cx: &App = cx;
    let state = session.read(cx);
    let head = state.items[span.head].id;
    let members = rows(state, span);
    let busy = running(state, span, &members);
    let (open, toggled) = state.step_groups.state(head);
    let fold = Fold::new(open, toggled, cx.reduce_motion());
    // One call among reasoning says what it did instead of counting to one.
    let (glyph, text, bad) = match members.as_slice() {
        _ if busy => (Lucide::SquareTerminal, live_text(state, span), None),
        [only] => {
            let (glyph, verb, target) = describe(only);
            let failed = only.tool.status == ToolStatus::Failed && only.kind != Member::Run;
            (glyph, format!("{verb} {target}"), failed.then(|| "失败".to_owned()))
        }
        _ => {
            let (text, failed) = summary(state, span);
            (Lucide::SquareTerminal, text, (failed > 0).then(|| format!("{failed} 条失败")))
        }
    };
    let label = match &bad { Some(bad) => format!("{text} · {bad}"), None => text.clone() };
    let contents = move |lit: bool| {
        h_flex().w_full().min_w_0().gap(px(9.)).when(lit, |row| row.text_color(color(theme::TEXT)))
            .child(icon(glyph).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                .text_color(step_tint(lit, theme::MUTED)).child(text.clone()))
            .when_some(bad.clone(), |row, bad| row.child(div().flex_none().text_size(px(12.5))
                .text_color(color(theme::RED)).child(bad)))
            .child(chevron(true, fold.angle).text_color(step_tint(lit, theme::FAINT)))
            .into_any_element()
    };
    let (pointer, keyboard) = (session.clone(), session.clone());
    let header = step_head(("step-group", head)).aria_expanded(open).aria_label(label)
        .on_click(move |_, _, cx| pointer.update(cx, |state, cx| state.toggle_step_group(head, cx)))
        .on_key_down(move |event, _, cx| if matches!(event.keystroke.key.as_str(), "enter" | "space") {
            cx.stop_propagation();
            keyboard.update(cx, |state, cx| state.toggle_step_group(head, cx));
        })
        .child(if busy { running_line(("step-group-sweep", head), contents) } else { contents(false) });
    let body = (fold.height > 0.).then(|| {
        let font = mono(cx);
        let mut panels = Vec::new();
        let mut lines = Vec::new();
        let mut members = members.iter().peekable();
        for index in span.head..=span.end {
            let item = &state.items[index];
            if let Some(row) = members.next_if(|row| row.item.id == item.id) {
                if row.kind == Member::Run {
                    panels.push(row.item.expanded.then(|| Opened::Command(panel_measure(row.tool))));
                    lines.push(command_member(session, row, cx));
                } else {
                    panels.push(None);
                    lines.push(info_member(row, cx));
                }
            } else if let ItemKind::Reasoning { text, .. } = &item.kind && !text.trim().is_empty() {
                // Reasoning keeps its place among the calls and still opens to its text.
                let fold = Fold::new(item.expanded, item.toggled, cx.reduce_motion());
                panels.push(item.expanded.then(|| Opened::Thought(plain_reasoning(text).into())));
                lines.push(thinking(session, item.id, text, item.expanded, fold, false));
            }
        }
        let body = step_body(vec![v_flex().w_full().gap(px(8.)).children(lines).into_any_element()]);
        fold.body(body, Rc::new(move |width, window, style| {
            let mut mono_style = style.clone();
            mono_style.font_family = font.clone();
            let inner = width - px(25.);
            px(step_plan::body_height(panels.len(),
                panels.iter().map(|panel| panel.as_ref().map(|panel| match panel {
                    Opened::Command(panel) => panel.height(inner, window, &mono_style),
                    Opened::Thought(text) => 14. + wrapped_rows(window, style, text, px(13.), inner - px(25.)) as f32 * 13. * 1.7,
                }))))
        }))
    });
    v_flex().w_full().child(header).children(body)
        .when_some(card, |group, card| group.child(div().mt(px(14.)).child(card)))
        .into_any_element()
}

/// The plugin card of the call that closes the group, drawn right after it,
/// as the call's own row would have drawn it.
fn closing_card(session: &Entity<Session>, span: Span, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let (id, project, server, method, output) = {
        let state = session.read(cx);
        let item = state.items.get(span.end)?;
        let ItemKind::Tool(tool) = &item.kind else { return None };
        if tool.status != ToolStatus::Done || !matches!(slot(state, span.end), Slot::Closing(_)) { return None; }
        let (server, method, _) = mcp_identity(tool)?;
        (item.id, state.project().to_owned(), server.to_owned(), method.to_owned(), tool.output.clone())
    };
    crate::workspace::plugin_surface::conversation_card(format!("plugin-card-{:?}-{id}", session.entity_id()),
        &project, &server, &method, &output, window, cx)
}

/// The glyph, verb and target that describe one call.
fn describe(row: &Row) -> (Lucide, &'static str, String) {
    let tool = row.tool;
    let running = matches!(tool.status, ToolStatus::Running | ToolStatus::Pending);
    match row.kind {
        Member::Browse => match tool.name.as_str() {
            _ if plain_read(tool) => (Lucide::Eye, if running { "正在读取" } else { "读取了" }, member_path(tool)),
            "ls" | "LS" => (Lucide::Eye, if running { "正在列出" } else { "列出了" }, member_path(tool)),
            _ => (Lucide::Eye, if running { "正在搜索" } else { "搜索了" },
                ["pattern", "query"].iter().find_map(|key| tool.input[*key].as_str()).map(str::to_owned).unwrap_or_else(|| member_path(tool))),
        },
        Member::Edit => (Lucide::Pencil, if running { "正在编辑" } else { "编辑了" }, member_path(tool)),
        Member::Image => (Lucide::Image, "查看图像", tool.input["paths"].get(0).and_then(Value::as_str).map(str::to_owned)
            .unwrap_or_else(|| ["path", "image", "file"].iter().find_map(|key| tool.input.get("arguments").unwrap_or(&tool.input)[*key].as_str())
                .unwrap_or_default().to_owned())),
        Member::Web => match tool.input["query"].as_str().filter(|query| !query.is_empty()) {
            Some(query) => (Lucide::Search, "搜索网页", query.to_owned()),
            None => (Lucide::Search, "打开网页", tool.input["url"].as_str().unwrap_or_default().to_owned()),
        },
        Member::Mcp => (Lucide::Wrench, if running { "正在调用" } else { "调用了" },
            mcp_title(tool).map_or_else(|| tool.name.clone(), |(source, action)| format!("{source} · {action}"))),
        Member::Run => (Lucide::SquareTerminal, match tool.status {
            ToolStatus::Running => "正在运行",
            ToolStatus::Pending => "等待运行",
            ToolStatus::Failed => "命令执行失败",
            ToolStatus::Stopped => "已停止",
            _ => "已运行",
        }, command_of(tool)),
    }
}

/// `已允许` beside a call whose approval was settled before it ran.
fn approval_mark(note: Option<&'static str>, lit: bool) -> Option<gpui_kit::Div> {
    note.map(|note| h_flex().flex_none().gap(px(4.)).text_size(px(12.5)).text_color(step_tint(lit, theme::FAINT))
        .child(icon(Lucide::ShieldCheck).size(px(13.)).text_color(color(theme::GREEN)))
        .child(note))
}

/// A read, edit, image, web search or MCP call: one line that does not open.
fn info_member(row: &Row, cx: &App) -> AnyElement {
    let tool = row.tool;
    let running = matches!(tool.status, ToolStatus::Running | ToolStatus::Pending);
    let (glyph, verb, target) = describe(row);
    let note = row.note;
    let counts = (row.kind == Member::Edit && !running).then(|| {
        let (added, removed) = member_counts(tool);
        line_counts_inline(added, removed, cx)
    });
    let failed = tool.status == ToolStatus::Failed;
    let font = mono(cx);
    let id = row.item.id;
    let contents = move |lit: bool| {
        h_flex().min_w_0().gap(px(9.)).when(lit, |line| line.text_color(color(theme::TEXT)))
            .child(icon(glyph).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().flex_none().child(verb))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                .font_family(font.clone()).child(target.clone()))
            .children(approval_mark(note, lit))
            .when(failed, |line| line.child(div().flex_none().text_size(px(12.5)).text_color(color(theme::RED)).child("✕ 失败")))
            .into_any_element()
    };
    h_flex().id(("step-group-member", id)).test_support().w_full().min_h(px(24.)).gap(px(9.))
        .text_size(px(13.5)).text_color(color(theme::MUTED))
        .child(if running { running_line(("step-group-member-sweep", id), contents) } else { contents(false) })
        .children(counts)
        .into_any_element()
}

/// A command in the group. It opens into a bordered panel, drawn only while open.
fn command_member(session: &Entity<Session>, row: &Row, cx: &App) -> AnyElement {
    let (item, tool, note) = (row.item, row.tool, row.note);
    let id = item.id;
    let open = item.expanded;
    let failed = tool.status == ToolStatus::Failed;
    let running = matches!(tool.status, ToolStatus::Running | ToolStatus::Pending);
    let (_, label, command) = describe(row);
    let font = mono(cx);
    let contents = move |lit: bool| {
        h_flex().w_full().min_w_0().gap(px(9.)).when(lit, |line| line.text_color(color(theme::TEXT)))
            .child(icon(Lucide::SquareTerminal).size(px(16.)).text_color(step_tint(lit, theme::FAINT)))
            .child(div().flex_none().text_color(if failed { color(theme::RED) } else { step_tint(lit, theme::MUTED) }).child(label))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                .font_family(font.clone()).text_size(px(13.)).text_color(step_tint(lit, theme::TEXT_2)).child(command.clone()))
            .children(approval_mark(note, lit))
            .child(chevron(open, 1.).text_color(step_tint(lit, theme::FAINT)))
            .into_any_element()
    };
    let keyboard = session.clone();
    let head = step_head(("step-group-command", id)).text_size(px(13.5)).aria_expanded(open)
        .on_click(toggle(session, id))
        .on_key_down(move |event, _, cx| if matches!(event.keystroke.key.as_str(), "enter" | "space") {
            cx.stop_propagation();
            keyboard.update(cx, |state, cx| state.toggle_expanded(id, cx));
        })
        .child(if running { running_line(("step-group-command-sweep", id), contents) } else { contents(false) });
    // A closed panel is not drawn at all, so it takes no height.
    v_flex().w_full().child(head).when(open, |member| member.child(step_body(vec![command_panel(id, tool, cx)])))
        .into_any_element()
}

/// A line in an open group that is itself open, for the group's height.
enum Opened {
    Command(Panel),
    Thought(SharedString),
}

struct Panel {
    command: SharedString,
    lines: usize,
    copy: bool,
    exit: bool,
}

impl Panel {
    fn height(&self, width: Pixels, window: &Window, mono: &gpui_kit::TextStyle) -> f32 {
        // Step body indent, then the panel's border and padding, as in command_panel.
        let text = (width - px(25. + 30.)).max(px(1.));
        let rows = wrapped_rows(window, mono, &self.command, px(12.5), text);
        step_plan::panel_height(rows, self.lines, self.copy, self.exit)
    }
}

fn exit_of(tool: &Tool) -> Option<i64> {
    let recorded = tool.input["exitCode"].as_i64().or_else(|| tool.input["exit_code"].as_i64());
    match tool.status {
        ToolStatus::Done | ToolStatus::Failed => step_plan::exit_code(recorded, &tool.output, tool.status == ToolStatus::Done),
        _ => None,
    }
}

fn shown_output(tool: &Tool) -> Vec<String> {
    let lines: Vec<&str> = tool.output.trim_end().lines().collect();
    let skip = lines.len().saturating_sub(OUTPUT_LINES);
    if lines.iter().all(|line| line.trim().is_empty()) { return Vec::new(); }
    lines[skip..].iter().map(|line| (*line).to_owned()).collect()
}

fn panel_measure(tool: &Tool) -> Panel {
    let failed = tool.status == ToolStatus::Failed || exit_of(tool).is_some_and(|code| code != 0);
    Panel {
        command: format!("$ {}", arg(tool, "command")).into(),
        lines: shown_output(tool).len(),
        copy: failed,
        exit: exit_of(tool).is_some() || failed,
    }
}

/// `Shell`, `$ command`, output scrolling past about 180px, and the exit code.
fn command_panel(id: u64, tool: &Tool, cx: &App) -> AnyElement {
    let code = exit_of(tool);
    let failed = tool.status == ToolStatus::Failed || code.is_some_and(|code| code != 0);
    let full = arg(tool, "command");
    let lines = shown_output(tool);
    let copied = format!("{full}\n{}", tool.output.trim_end());
    let exit = match code {
        Some(code) => Some(format!("退出码 {code}")),
        None if failed => Some("命令执行失败".to_owned()),
        None => None,
    };
    v_flex().id(("step-group-panel", id)).test_support().w_full().min_w_0()
        .border_1().border_color(color(theme::LINE)).rounded(px(12.)).bg(color(theme::RAISED))
        .pt(px(10.)).px(px(14.)).pb(px(8.))
        .child(div().mb(px(6.)).text_size(px(12.5)).text_color(color(theme::TEXT_2)).child("Shell"))
        .child(h_flex().items_start().min_w_0().font_family(mono(cx)).text_size(px(12.5)).line_height(relative(1.65))
            .text_color(color(theme::TEXT_2))
            .child(div().flex_none().text_color(color(theme::FAINT)).child("$\u{00a0}"))
            .child(div().flex_1().min_w_0().child(gpui_kit::base::SelectableText::new(("step-group-command-text", id), full))))
        .when(!lines.is_empty(), |panel| panel.child(v_flex().id(("step-group-output", id)).test_support()
            .mt(px(6.)).pr(px(6.)).max_h(px(180.)).overflow_y_scroll()
            .font_family(mono(cx)).text_size(px(12.5)).line_height(relative(1.75)).text_color(color(theme::MUTED))
            .children(lines.into_iter().map(|line| div().child(if line.is_empty() { "\u{00a0}".to_owned() } else { line })))))
        .when(failed, |panel| panel.child(h_flex().justify_end().mt(px(2.)).child(
            icon_button(("step-group-copy", id), Lucide::Copy, 24.).test_support()
                .role(Role::Button).tab_index(0).aria_label("复制输出")
                .text_color(color(theme::FAINT)).hover(|style| style.text_color(color(theme::TEXT)))
                .focus_visible(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("复制输出").build(window, cx))
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))))))
        .when_some(exit, |panel, exit| panel.child(h_flex().justify_end().mt(px(6.)).text_size(px(12.))
            .text_color(color(if failed { theme::RED } else { theme::FAINT })).child(exit)))
        .into_any_element()
}
