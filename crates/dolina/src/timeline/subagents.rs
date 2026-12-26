use super::*;

fn crew_method(item: &Item) -> Option<(&str, &Value)> {
    let ItemKind::Tool(tool) = &item.kind else { return None };
    if let Some((server, method, args)) = mcp_identity(tool) {
        return matches!(server, "dolina-crew" | "dolina_crew").then_some((method, args));
    }
    // Gemini omits the MCP name. Offline replay has no configured servers,
    // but the original call id still includes the server and method.
    let (qualified, _) = tool.call_id.rsplit_once("__")?;
    let method = qualified.strip_prefix("mcp_dolina-crew_")
        .or_else(|| qualified.strip_prefix("mcp_dolina_crew_"))?;
    Some((method, &tool.input))
}

pub(super) fn team_call(item: &Item) -> Option<&str> {
    use crate::crew::development::{FOLLOW_UP, STATUS, TOOL};
    let (method, _) = crew_method(item)?;
    matches!(method, TOOL | FOLLOW_UP | STATUS | crate::crew::call::DELEGATE).then_some(method)
}

pub(crate) fn delegation(item: &Item) -> Option<&Value> {
    let (method, args) = crew_method(item)?;
    (method == crate::crew::call::DELEGATE).then_some(args)
}

pub(crate) fn team_row(session: &Session, user: u64) -> Option<usize> {
    let row = session.index_of(user)?;
    if delegation(&session.items[row]).is_some() {
        return Some(row);
    }
    let start = row + 1;
    session.items[start..]
        .iter()
        .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
        .enumerate()
        .filter(|(_, item)| team_call(item) == Some(crate::crew::development::TOOL))
        .max_by_key(|(_,item)| matches!(&item.kind,ItemKind::Tool(tool) if !matches!(tool.status,ToolStatus::Failed|ToolStatus::Denied)))
        .map(|(i,_)|i)
        .map(|i| start + i)
}

pub(crate) fn member_row(
    session: &Entity<Session>,
    index: usize,
    narrow: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    // The transcript spaces its children. Merged tools must not occupy a row.
    let mut plan = step_group::Plan::default();
    let span = plan.locate(session.read(cx), index);
    if span.is_some_and(|span| span.head != index) {
        return None;
    }
    Some(render_item(
        session,
        index,
        CardDisplay::Default,
        span.map(|s| (s, &plan)),
        narrow,
        window,
        cx,
    ))
}

pub(crate) fn proposal_row(
    member: &Entity<Session>,
    index: usize,
    proposal: &crate::crew::development::Proposal,
    cx: &App,
) -> AnyElement {
    let item = &member.read(cx).items[index];
    let id = item.id;
    let fold = Fold::new(item.expanded, item.toggled, cx.reduce_motion());
    let mut paths = Vec::new();
    let mut code = String::new();
    for (path, before, after) in proposal.edits() {
        if !paths.contains(&path) {
            paths.push(path);
        }
        code.push_str(path);
        code.push('\n');
        for line in before.lines() {
            code.push_str(&format!("− {line}\n"));
        }
        for line in after.lines() {
            code.push_str(&format!("+ {line}\n"));
        }
    }
    let body = (fold.height > 0.).then(|| {
        let code: SharedString = code.into();
        let content = div().text_size(px(12.5)).font_family(mono(cx)).line_height(relative(1.75))
            .text_color(color(theme::TEXT_2)).child(code.clone());
        let region = TimelineScroll::item(member, ("proposal-output", id), "修改提议", OUTPUT_HEIGHT, content);
        fold.output(region, code, 12.5, COMMAND_LINE_HEIGHT, Some(mono(cx)))
    });
    v_flex()
        .w_full()
        .child(
            h_flex()
                .id(("agent-proposal", id))
                .aria_label(format!("拟修改 {}", paths.join("、")))
                .aria_expanded(item.expanded)
                .test_support()
                .role(Role::Button)
                .tab_index(0)
                .gap(px(8.))
                .cursor_pointer()
                .text_color(color(theme::MUTED))
                .text_size(px(14.))
                .hover(|style| style.text_color(color(theme::TEXT)))
                .focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(icon(Lucide::Pencil))
                .child(format!("拟修改 {} 个文件", paths.len()))
                .child(
                    div()
                        .min_w_0()
                        .text_ellipsis()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .font_family(mono(cx))
                        .child(paths.join("、")),
                )
                .child(chevron(true, fold.angle))
                .on_click(toggle(member, id)),
        )
        .children(body)
        .into_any_element()
}

pub(crate) fn team_step(
    session: &Entity<Session>,
    index: usize,
    narrow: bool,
    cx: &mut App,
) -> Option<AnyElement> {
    use crate::workspace::subagents::{mark, marks, open, status};
    let state = session.read(cx);
    let item = state.items.get(index)?;
    let method = team_call(item)?;
    let delegated = method == crate::crew::call::DELEGATE;
    let user = if delegated {
        item.id
    } else {
        state.items[..index]
            .iter()
            .rev()
            .find(|item| matches!(item.kind, ItemKind::User { .. }))?
            .id
    };
    let team = state.development_log.get(&user)?;
    if !delegated
        && (method != crate::crew::development::TOOL || team_row(state, user) != Some(index))
    {
        return if matches!(&item.kind,ItemKind::Tool(t) if t.status==ToolStatus::Failed) {
            None
        } else {
            Some(div().into_any_element())
        };
    }
    use gpui_kit::component::{Sizable as _, Size, spinner::Spinner};
    let team = team.clone();
    let progress = &team.progress;
    let count = team.members.len();
    if count == 0 || count != progress.tasks.len() {
        return None;
    }
    let running = |i| crate::workspace::subagents::active(progress, i);
    let mut summary = if (0..count).all(|i| progress.last(i) == Some("已完成")) {
        format!("{count} 个子智能体已完成")
    } else if (0..count).all(running) {
        format!("{count} 个子智能体正在工作")
    } else {
        format!("{count} 个子智能体 · {}", status(progress))
    };
    let expanded = !item.expanded;
    if !expanded && !narrow && count <= 3 {
        let names = (0..count).map(|i| progress.name(i)).collect::<Vec<_>>();
        summary.push_str(&format!(" · {}", names.join("、")));
    }
    let fold = Fold::new(expanded, item.toggled, cx.reduce_motion());
    let header = h_flex()
        .id(("agent-log", user))
        .test_support()
        .role(Role::Button)
        .aria_label(summary.clone())
        .aria_expanded(expanded)
        .tab_index(0)
        .min_w_0()
        .min_h(px(28.))
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(color(theme::TEXT_2))
        .hover(|style| style.text_color(color(theme::TEXT)))
        .focus_visible(|style| style.bg(color(theme::HOVER)))
        .child(marks(std::iter::once(&team)))
        .child(div().min_w_0().child(summary))
        .child(chevron(true, fold.angle))
        .on_click(toggle(session, item.id));
    let source = session.downgrade();
    let heading = h_flex()
        .w_full()
        .justify_between()
        .gap(px(8.))
        .child(header)
        .child(
            h_flex()
                .id(("agent-overview", user))
                .aria_label("子智能体总览")
                .test_support()
                .role(Role::Button)
                .tab_index(0)
                .flex_none()
                .cursor_pointer()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .text_size(px(13.))
                .text_color(color(theme::TEXT_2))
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                .child("总览")
                .focus_visible(|style| style.bg(color(theme::HOVER)))
                .on_click(move |_, window, cx| open(source.clone(), None, window, cx)),
        );
    let body = (fold.height > 0.).then(|| {
        let mut measures = Vec::new();
        let (indent, pad, gap, vertical) = if narrow {
            (4., 4., 7., 9.)
        } else {
            (10., 8., 10., 10.)
        };
        let rows = team.members.iter().enumerate().map(|(i, member)| {
            let phase = progress.last(i).unwrap_or("运行中");
            let (label, tint, glyph) = match phase {
                "已完成" => ("已完成", theme::GREEN, Some(Lucide::Check)),
                "未完成" => ("失败", theme::RED, Some(Lucide::X)),
                "已停止" => ("已停止", theme::MUTED, Some(Lucide::Square)),
                "等待确认" => ("等待确认", theme::ACCENT_TEXT, None),
                _ => ("运行中", theme::ACCENT_TEXT, None),
            };
            let badge = if let Some(glyph) = glyph {
                icon(glyph).size(px(14.)).into_any_element()
            } else if cx.reduce_motion() {
                div()
                    .size(px(7.))
                    .rounded_full()
                    .bg(color(tint))
                    .into_any_element()
            } else {
                Spinner::new()
                    .color(color(tint))
                    .with_size(Size::Size(px(13.)))
                    .into_any_element()
            };
            let title: SharedString = progress.name(i).into();
            let mut text = Session::member_preview(
                member,
                session,
                user,
                progress.delegated,
                phase == "未完成",
                cx,
            );
            if text.is_empty() {
                if phase == "未完成" {
                    text = member
                        .read(cx)
                        .last_error()
                        .unwrap_or_else(|| "成员未返回结果".into());
                } else if running(i) {
                    text = member
                        .read(cx)
                        .activity()
                        .unwrap_or_else(|| progress.tasks[i].clone());
                } else if progress.tasks[i] != title.as_ref() {
                    text = format!("任务：{}", progress.tasks[i]);
                }
            }
            let note: SharedString = text.into();
            if fold.height < 1. {
                measures.push((title.clone(), note.clone(), label.chars().count()));
            }
            let source = session.downgrade();
            v_flex()
                .id(("agent-event", i))
                .aria_label(format!("{title} · {label}，查看完整工作记录"))
                .test_support()
                .role(Role::Button)
                .tab_index(0)
                .w_full()
                .min_w_0()
                .px(px(pad))
                .py(px(vertical))
                .gap(px(4.))
                .rounded(px(9.))
                .cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER)))
                .focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(gap))
                        .child(mark(progress, i, 18.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(14.5))
                                .line_height(px(22.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color(theme::TEXT))
                                .child(title),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap(px(6.))
                                .text_size(px(12.5))
                                .text_color(color(tint))
                                .child(badge)
                                .child(label),
                        ),
                )
                .when(!note.is_empty(), |row| {
                    row.child(
                        div().pl(px(if narrow { 0. } else { 28. })).min_w_0().child(
                            div()
                                .id(("agent-note", i))
                                .test_support()
                                .text_size(px(14.))
                                .line_height(px(23.1))
                                .text_color(color(theme::TEXT_2))
                                .text_ellipsis()
                                .line_clamp(3)
                                .max_h(px(69.3))
                                .child(note),
                        ),
                    )
                })
                .on_click(move |_, window, cx| open(source.clone(), Some((user, i)), window, cx))
        });
        let body = v_flex()
            .id(("agent-events", user))
            .test_support()
            .mt(px(6.))
            .mb(px(4.))
            .ml(px(7.))
            .pl(px(indent))
            .gap(px(3.))
            .border_l_1()
            .border_color(color(theme::LINE))
            .children(rows)
            .into_any_element();
        fold.body(
            body,
            Rc::new(move |width, window, style| {
                let content = width - px(8. + indent + pad * 2.);
                let mut total = 10. + 3. * (count - 1) as f32;
                for (title, note, chars) in &measures {
                    let space = content - px(18. + 2. * gap + 20. + *chars as f32 * 12.5);
                    total += vertical * 2.
                        + 22. * wrapped_rows(window, style, title, px(14.5), space) as f32;
                    if !note.is_empty() {
                        let w = content - px(if narrow { 0. } else { 28. });
                        total +=
                            4. + 23.1 * wrapped_rows(window, style, note, px(14.), w).min(3) as f32;
                    }
                }
                px(total)
            }),
        )
    });
    Some(
        v_flex()
            .w_full()
            .pb(px(10.))
            .child(heading)
            .children(body)
            .into_any_element(),
    )
}

pub(crate) struct Relay {
    pub icon: Lucide,
    pub title: String,
    pub summary: String,
    pub text: String,
}

impl Relay {
    pub fn peer(title: String, text: String) -> Self {
        Self {
            icon: Lucide::MessageCircle,
            title,
            text,
            summary: String::new(),
        }
    }

    pub fn report(to: &str, text: String) -> Self {
        let first = text
            .trim()
            .split(['。', '！', '；', '\n'])
            .next()
            .unwrap_or("");
        let mut summary = first.chars().take(26).collect::<String>();
        if summary.len() < first.len() {
            summary.push('…');
        }
        Self {
            icon: Lucide::Send,
            title: format!("向{to}汇报"),
            summary,
            text,
        }
    }

    pub fn summary(mut self, summary: &str) -> Self {
        self.summary = summary.into();
        self
    }
}

pub(crate) fn relay_row(
    id: String,
    relay: Relay,
    state: Option<(bool, Instant)>,
    window: &mut Window,
    cx: &App,
    on_toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let open = state.is_some_and(|(open, _)| open);
    let changed = state.map(|(_, time)| time);
    let fold = Fold::new(open, changed, cx.reduce_motion());
    if !cx.reduce_motion() && changed.is_some_and(|t| t.elapsed() < HANDOFF_EXPAND) {
        window.request_animation_frame();
    }
    let body = (fold.height > 0.).then(|| {
        let text: SharedString = relay.text.into();
        let content = div().child(div().id(SharedString::from(format!("{id}-detail"))).test_support()
            .text_size(px(14.)).line_height(relative(1.65)).text_color(color(theme::TEXT_2)).child(text.clone()));
        let region = TimelineScroll::named(format!("{id}-output"), "成员记录", content);
        fold.output(region, text, 14., 14. * 1.65, None)
    });
    v_flex()
        .w_full()
        .child(
            step_head(SharedString::from(id))
                .aria_label(
                    format!("{} {}", relay.title, relay.summary)
                        .trim()
                        .to_owned(),
                )
                .aria_expanded(open)
                .child(
                    icon(relay.icon)
                        .size(px(16.))
                        .text_color(color(theme::FAINT)),
                )
                .child(
                    div()
                        .flex_none()
                        .max_w(relative(0.72))
                        .truncate()
                        .child(relay.title),
                )
                .when(!relay.summary.is_empty(), |row| {
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(color(theme::MUTED))
                            .child(relay.summary),
                    )
                })
                .child(chevron(true, fold.angle))
                .on_click(on_toggle),
        )
        .children(body)
        .into_any_element()
}
