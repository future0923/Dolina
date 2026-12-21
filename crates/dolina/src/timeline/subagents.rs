use super::*;

fn development_call(item: &Item) -> Option<&str> {
    use crate::crew::development::{FOLLOW_UP, STATUS, TOOL};
    let ItemKind::Tool(tool) = &item.kind else {
        return None;
    };
    let (server, method, _) = mcp_identity(tool)?;
    (matches!(server, "dolina-crew" | "dolina_crew") && matches!(method, TOOL | FOLLOW_UP | STATUS))
        .then_some(method)
}

pub(crate) fn team_row(session: &Session, user: u64) -> Option<usize> {
    let start = session.index_of(user)? + 1;
    session.items[start..]
        .iter()
        .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
        .enumerate()
        .filter(|(_, item)| development_call(item) == Some(crate::crew::development::TOOL))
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
    if step_group::locate(session.read(cx), index).is_some_and(|span| span.head != index) {
        return None;
    }
    Some(render_item(
        session,
        index,
        CardDisplay::Default,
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
        let body = step_body(vec![
            div()
                .text_size(px(12.5))
                .font_family(mono(cx))
                .line_height(relative(1.75))
                .text_color(color(theme::TEXT_2))
                .child(code.clone())
                .into_any_element(),
        ]);
        fold.text(body, code, 12.5, 12.5 * 1.75, Some(mono(cx)))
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
    shortcut: bool,
    cx: &App,
) -> Option<AnyElement> {
    use crate::workspace::subagents::{mark, marks, open, status};
    let state = session.read(cx);
    let item = state.items.get(index)?;
    let method = development_call(item)?;
    let user = state.items[..index]
        .iter()
        .rev()
        .find(|item| matches!(item.kind, ItemKind::User { .. }))?
        .id;
    let team = state.development_log.get(&user)?;
    if method != crate::crew::development::TOOL || team_row(state, user) != Some(index) {
        return if matches!(&item.kind,ItemKind::Tool(t) if t.status==ToolStatus::Failed) {
            None
        } else {
            Some(div().into_any_element())
        };
    }
    let progress = &team.progress;
    let count = progress.tasks.len();
    let mut names = (0..count).map(|i| progress.name(i)).collect::<Vec<_>>();
    let last = names.pop()?;
    let participants = if names.is_empty() {
        last
    } else {
        format!("{}和{last}", names.join("、"))
    };
    let summary = if (0..count).all(|i| progress.last(i) == Some("已完成")) {
        "已完成".into()
    } else {
        status(progress)
    };
    let fold = Fold::new(!item.expanded, item.toggled, cx.reduce_motion());
    let header = h_flex()
        .id(("agent-log", user))
        .test_support()
        .role(Role::Button)
        .aria_label("展开或收起子智能体状态")
        .aria_expanded(!item.expanded)
        .tab_index(0)
        .min_w_0()
        .min_h(px(25.))
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(color(theme::MUTED))
        .hover(|style| style.text_color(color(theme::TEXT)))
        .focus_visible(|style| style.bg(color(theme::HOVER)))
        .child(marks(std::iter::once(team)))
        .child(div().min_w_0().child(format!("{participants} {summary}")))
        .child(chevron(true, fold.angle))
        .on_click(toggle(session, item.id));
    let source = session.downgrade();
    let heading = h_flex().gap(px(8.)).child(header).when(shortcut, |row| {
        row.child(
            h_flex()
                .id(("agent-overview", user))
                .aria_label("子智能体总览")
                .test_support()
                .role(Role::Button)
                .tab_index(0)
                .flex_none()
                .cursor_pointer()
                .px(px(7.))
                .py(px(4.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .text_color(color(theme::MUTED))
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                .child("总览")
                .focus_visible(|style| style.bg(color(theme::HOVER)))
                .on_click(move |_, window, cx| open(source.clone(), None, window, cx)),
        )
    });
    let body = (fold.height > 0.).then(|| {
        let events = progress
            .events
            .iter()
            .enumerate()
            .map(|(seq, (i, action, _))| {
                let i = *i;
                let source = session.downgrade();
                h_flex()
                    .id(("agent-event", seq))
                    .aria_label(format!("{} {action}", progress.name(i)))
                    .test_support()
                    .role(Role::Button)
                    .tab_index(0)
                    .h(px(32.))
                    .px(px(7.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(13.5))
                    .text_color(color(theme::MUTED))
                    .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                    .focus_visible(|style| style.bg(color(theme::HOVER)))
                    .child(mark(progress, i, 14.))
                    .child(format!("{} {action}", progress.name(i)))
                    .on_click(move |_, window, cx| {
                        open(source.clone(), Some((user, i)), window, cx)
                    })
            });
        let height = 10. + 32. * progress.events.len() as f32;
        let body = v_flex()
            .id(("agent-events", user))
            .test_support()
            .items_start()
            .mt(px(8.))
            .mb(px(2.))
            .ml(px(7.))
            .pl(px(10.))
            .border_l_1()
            .border_color(color(theme::LINE))
            .children(events)
            .into_any_element();
        fold.body(body, Rc::new(move |_, _, _| px(height)))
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
        let body = step_body(vec![
            div()
                .id(SharedString::from(format!("{id}-detail")))
                .test_support()
                .text_size(px(14.))
                .line_height(relative(1.65))
                .text_color(color(theme::TEXT_2))
                .child(text.clone())
                .into_any_element(),
        ]);
        fold.text(body, text, 14., 14. * 1.65, None)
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
