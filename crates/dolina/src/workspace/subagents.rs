mod motifs;
use super::*;
use crate::crew::development::{Progress, Proposal};
use gpui_kit::TestSupportExt as _;
pub(crate) use motifs::Palette;

#[derive(Default, Clone)]
pub(crate) struct Team {
    pub progress: Rc<Progress>,
    pub members: Vec<Entity<Session>>,
}

#[derive(Default)]
pub(super) struct Dock {
    owner: Option<EntityId>,
    pub(super) closed: Vec<ReviewTab>,
    members: Vec<ReviewTab>,
    watching: Option<Subscription>,
    tabs: ScrollHandle,
    tab_width: std::cell::Cell<f32>,
    // One provider message may contain a proposal, a report, and multiple
    // peer messages. Each disclosure keeps its own state across tab switches.
    disclosures: HashMap<(EntityId, u64, usize), (bool, Instant)>,
    scrolls: HashMap<(u64, usize), ScrollHandle>,
}

pub(crate) fn mark(progress: &Progress, index: usize, size: f32) -> AnyElement {
    gpui_kit::img(motifs::path(progress, index))
        .size(px(size))
        .flex_none()
        .into_any_element()
}

pub(crate) fn marks<'a>(teams: impl Iterator<Item = &'a Team>) -> impl IntoElement {
    h_flex().gap(px(3.)).flex_none().children(
        teams
            .flat_map(|team| (0..team.members.len()).map(move |i| mark(&team.progress, i, 14.)))
            .take(4),
    )
}

pub(crate) fn active(progress: &Progress, index: usize) -> bool {
    !matches!(progress.last(index), Some("已完成" | "未完成" | "已停止"))
}

pub(crate) fn status(progress: &Progress) -> String {
    let mut counts = [0usize; 4];
    for index in 0..progress.tasks.len() {
        counts[match progress.last(index) {
            Some("已完成") => 1,
            Some("未完成") => 2,
            Some("已停止") => 3,
            _ => 0,
        }] += 1;
    }
    counts
        .into_iter()
        .zip(["活跃", "完成", "失败", "已停止"])
        .filter(|(n, _)| *n > 0)
        .map(|(n, state)| format!("{n} {state}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn open(
    session: WeakEntity<Session>,
    member: Option<(u64, usize)>,
    window: &mut Window,
    cx: &mut App,
) {
    Workspace::with_global(window, cx, move |workspace, window, cx| {
        let Some(session) = session.upgrade() else {
            return;
        };
        let Some(index) = workspace
            .panes
            .iter()
            .position(|pane| pane.read(cx).active_session() == Some(&session))
        else {
            return;
        };
        workspace.focus_pane(index, false, window, cx);
        workspace.sync_agent_tabs(cx);
        let tab = member.map_or(ReviewTab::Agents, |(turn, i)| ReviewTab::Member(turn, i));
        workspace.show_dock_tab(tab, window, cx);
    });
}

pub(crate) fn card(session: &Entity<Session>, cx: &App) -> Option<AnyElement> {
    let state = session.read(cx);
    let teams = state.development_log.values().collect::<Vec<_>>();
    if teams.is_empty() {
        return None;
    }
    let running = teams
        .iter()
        .map(|team| {
            (0..team.members.len())
                .filter(|&index| active(&team.progress, index))
                .count()
        })
        .sum::<usize>();
    let count = teams.iter().map(|team| team.members.len()).sum::<usize>();
    let session = session.downgrade();
    Some(
        v_flex()
            .gap(px(8.))
            .text_size(px(12.5))
            .text_color(color(theme::MUTED))
            .child("子智能体")
            .child(
                h_flex()
                    .id("card-subagents")
                    .test_support()
                    .role(Role::Button)
                    .tab_index(0)
                    .aria_label("子智能体总览")
                    .cursor_pointer()
                    .gap(px(9.))
                    .mx(px(-6.))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .hover(|style| style.bg(color(theme::HOVER)))
                    .focus_visible(|style| style.bg(color(theme::HOVER)))
                    .child(marks(teams.iter().rev().copied()))
                    .child(div().flex_1().text_color(color(theme::TEXT_2)).child(
                        if teams.len() == 1 {
                            status(&teams[0].progress)
                        } else {
                            format!("{running} 活跃 · {} 已结束", count - running)
                        },
                    ))
                    .child(
                        Icon::new(Lucide::ChevronRight)
                            .size(px(12.))
                            .text_color(color(theme::FAINT)),
                    )
                    .on_click(move |_, window, cx| open(session.clone(), None, window, cx)),
            )
            .into_any_element(),
    )
}

impl Workspace {
    pub(super) fn sync_agent_tabs(&mut self, cx: &App) {
        let session = self.focused_session(cx);
        let owner = session.as_ref().map(Entity::entity_id);
        if self.dock.owner != owner {
            self.dock = Dock {
                owner,
                ..Default::default()
            };
            if matches!(self.review_tab, ReviewTab::Agents | ReviewTab::Member(..)) {
                self.review_open = false;
                self.review_tab = ReviewTab::Changes;
            }
        }
        if matches!(self.review_tab, ReviewTab::Agents | ReviewTab::Member(..))
            && self
                .agent_tabs(cx)
                .iter()
                .all(|(tab, _)| *tab != self.review_tab)
        {
            self.review_tab = ReviewTab::Changes;
            self.review_open = false;
            self.dock.watching = None;
        }
    }

    fn agent_tabs(&self, cx: &App) -> Vec<(ReviewTab, String)> {
        let mut tabs = Vec::new();
        if changes_on() {
            tabs.push((ReviewTab::Changes, "改动".to_owned()));
        }
        if let Some(session) = self.focused_session(cx) {
            let teams = &session.read(cx).development_log;
            if !teams.is_empty() {
                tabs.push((ReviewTab::Agents, "子智能体".to_owned()));
                for &tab in &self.dock.members {
                    if let ReviewTab::Member(turn, index) = tab
                        && let Some(team) = teams.get(&turn)
                        && index < team.members.len()
                    {
                        tabs.push((tab, team.progress.name(index)));
                    }
                }
            }
        }
        tabs.push((ReviewTab::Terminal, "终端".to_owned()));
        tabs.retain(|(tab, _)| !self.dock.closed.contains(tab));
        tabs
    }

    fn show_dock_tab(&mut self, tab: ReviewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.watching = None;
        if let ReviewTab::Member(turn, index) = tab {
            let Some(member) = self.focused_session(cx).and_then(|s| {
                s.read(cx)
                    .development_log
                    .get(&turn)?
                    .members
                    .get(index)
                    .cloned()
            }) else {
                return;
            };
            member.update(cx, |s,cx| s.load_member_history(cx));
            if !self.dock.members.contains(&tab) {
                self.dock.members.push(tab);
            }
            self.dock.scrolls.entry((turn, index)).or_default();
            self.dock.watching = Some(cx.observe(&member, |_, _, cx| cx.notify()));
        }
        self.dock.closed.retain(|other| *other != tab);
        self.review_tab = tab;
        self.reveal_review_tab(cx);
        self.review_open = true;
        self.review_wide = false;
        self.sidebar_peek = false;
        self.dock_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn reveal_review_tab(&self, cx: &App) {
        if let Some(position) = self
            .agent_tabs(cx)
            .iter()
            .position(|(id, _)| *id == self.review_tab)
        {
            self.dock.tabs.scroll_to_item(position);
        }
    }

    fn close_dock_tab(&mut self, tab: ReviewTab, window: &mut Window, cx: &mut Context<Self>) {
        if let ReviewTab::Member(turn, index) = tab {
            self.dock.members.retain(|other| *other != tab);
            self.dock.scrolls.remove(&(turn, index));
        } else {
            self.dock.closed.push(tab);
        }
        let left = self.agent_tabs(cx);
        if left.is_empty() {
            self.dock.closed.clear();
            self.dock.watching = None;
            self.review_tab = if changes_on() {
                ReviewTab::Changes
            } else {
                ReviewTab::Terminal
            };
            self.toggle_review(cx);
        } else if self.review_tab == tab {
            let next = if matches!(tab, ReviewTab::Member(..))
                && left.iter().any(|(tab, _)| *tab == ReviewTab::Agents)
            {
                ReviewTab::Agents
            } else {
                left[0].0
            };
            self.show_dock_tab(next, window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_review(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gutter = (f32::from(window.viewport_size().width) * 0.02).clamp(16., 32.);
        let tabs = self.agent_tabs(cx);
        let current = if self.review_tab == ReviewTab::Changes && !changes_on() {
            ReviewTab::Terminal
        } else {
            self.review_tab
        };
        if self.dock.tab_width.replace(width) != width {
            self.reveal_review_tab(cx);
        }
        let compact = tabs.len() >= 5 || width < 500.;
        let count = self.review.read(cx).file_count();
        let buttons = tabs
            .into_iter()
            .map(|(tab, label)| {
                let selected = current == tab;
                let (id, icon) = match tab {
                    ReviewTab::Changes => ("review-tab-changes".to_string(), Some(Lucide::Diff)),
                    ReviewTab::Terminal => (
                        "review-tab-terminal".to_string(),
                        Some(Lucide::SquareTerminal),
                    ),
                    ReviewTab::Agents => ("review-tab-agents".to_string(), Some(Lucide::Bot)),
                    ReviewTab::Member(turn, index) => (format!("review-tab-{turn}-{index}"), None),
                };
                let group = SharedString::from(id.clone());
                let close = SharedString::from(format!("{id}-close"));
                h_flex()
                    .id(group.clone())
                    .test_support()
                    .role(Role::Tab)
                    .aria_selected(selected)
                    .tab_index(0)
                    .aria_label(label.clone())
                    .group(group.clone())
                    .cursor_pointer()
                    .flex_none()
                    .h(px(32.))
                    .max_w(px(210.))
                    .pl(px(if compact { 6. } else { 10. }))
                    .pr(px(if compact { 2. } else { 4. }))
                    .gap(px(if compact { 4. } else { 7. }))
                    .text_size(px(13.))
                    .rounded(px(9.))
                    .text_color(color(if selected { theme::TEXT } else { theme::MUTED }))
                    .when(selected, |row| row.bg(color(theme::RAISED_2)))
                    .when(!selected, |row| {
                        row.hover(|style| {
                            style
                                .bg(color(theme::HOVER))
                                .text_color(color(theme::TEXT_2))
                        })
                    })
                    .focus_visible(|style| style.bg(color(theme::HOVER)))
                    .when_some(icon, |row, glyph| row.child(Icon::new(glyph).size(px(13.))))
                    .when_some(
                        match tab {
                            ReviewTab::Member(turn, index) => {
                                self.focused_session(cx).and_then(|s| {
                                    s.read(cx)
                                        .development_log
                                        .get(&turn)
                                        .map(|team| mark(&team.progress, index, 14.))
                                })
                            }
                            _ => None,
                        },
                        |row, icon| row.child(icon),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(label.clone()),
                    )
                    .when(!compact && tab == ReviewTab::Changes && count > 0, |row| {
                        row.child(
                            div()
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(color(theme::HOVER))
                                .text_size(px(11.5))
                                .child(count.to_string()),
                        )
                    })
                    .child(
                        icon_button(close, Lucide::X, 20.)
                            .test_support()
                            .role(Role::Button)
                            .tab_index(0)
                            .aria_label(format!("关闭{label}"))
                            .when(!selected, |button| {
                                button
                                    .opacity(0.)
                                    .group_hover(group, |style| style.opacity(1.))
                                    .focus_visible(|style| style.opacity(1.))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_dock_tab(tab, window, cx)
                            })),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.show_dock_tab(tab, window, cx)),
                    )
            })
            .collect::<Vec<_>>();
        let body = match current {
            ReviewTab::Changes => div()
                .flex_1()
                .min_h_0()
                .child(self.review.clone())
                .into_any_element(),
            ReviewTab::Terminal => self.render_terminal(cx),
            ReviewTab::Agents => self.render_agents(gutter, cx),
            ReviewTab::Member(turn, index) => self.render_agent(turn, index, width, window, cx),
        };
        v_flex()
            .id("review-dock")
            .track_focus(&self.dock_focus)
            .w(px(width))
            .flex_none()
            .h_full()
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && this.review_open {
                        this.toggle_review(cx);
                        this.focus_pane(this.focused, true, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .bg(color(theme::PANEL))
            .border_l_1()
            .border_color(color(theme::LINE))
            .child(
                h_flex()
                    .h(px(52.))
                    .flex_none()
                    .gap(px(4.))
                    .pl(px(10.))
                    .pr(px(8.))
                    .border_b_1()
                    .border_color(color(theme::LINE_SOFT))
                    .child(
                        h_flex()
                            .id("right-tabs")
                            .min_w_0()
                            .gap(px(if compact { 1. } else { 4. }))
                            .overflow_x_scroll()
                            .track_scroll(&self.dock.tabs)
                            .children(buttons),
                    )
                    .child(window_drag_area(div().id("review-drag").flex_1().h_full()))
                    .child(
                        icon_button("close-review", Lucide::X, 28.)
                            .role(Role::Button)
                            .tab_index(0)
                            .aria_label("关闭右侧面板")
                            .focus_visible(|style| style.bg(color(theme::HOVER)))
                            .test_support()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_review(cx))),
                    ),
            )
            .child(body)
    }

    fn render_agents(&self, gutter: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = self.focused_session(cx) else {
            return div().into_any_element();
        };
        let teams = &session.read(cx).development_log;
        let mut list = v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .pt(px(22.))
            .pb(px(40.))
            .px(px(gutter))
            .gap(px(28.));
        for live in [true, false] {
            let mut rows = Vec::new();
            for (&turn, team) in teams.iter().rev() {
                let progress = &team.progress;
                for index in 0..team.members.len() {
                    if active(progress, index) != live {
                        continue;
                    }
                    let phase = progress.last(index).unwrap_or("运行中");
                    let state = match phase {
                        "未完成" => "失败".into(),
                        "开始工作" => "运行中".to_owned(),
                        other => other.to_owned(),
                    };
                    rows.push(
                        h_flex()
                            .id(SharedString::from(format!("agent-{turn}-{index}")))
                            .test_support()
                            .role(Role::Button)
                            .aria_label(progress.name(index))
                            .tab_index(0)
                            .cursor_pointer()
                            .gap(px(12.))
                            .mx(px(-8.))
                            .px(px(8.))
                            .h(px(42.))
                            .rounded(px(8.))
                            .hover(|style| style.bg(color(theme::HOVER)))
                            .focus_visible(|style| style.bg(color(theme::HOVER)))
                            .child(mark(progress, index, 20.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(14.))
                                    .text_color(color(theme::TEXT))
                                    .child(progress.name(index)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(color(if live {
                                        theme::ACCENT_TEXT
                                    } else if phase == "未完成" {
                                        theme::RED
                                    } else {
                                        theme::MUTED
                                    }))
                                    .child(state),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.show_dock_tab(ReviewTab::Member(turn, index), window, cx)
                            })),
                    );
                }
            }
            let title = if live { "活跃" } else { "已结束" };
            list = list.child(
                v_flex()
                    .text_color(color(theme::MUTED))
                    .text_size(px(13.))
                    .child(div().mb(px(6.)).child(format!("{title} · {}", rows.len())))
                    .when(rows.is_empty(), |group| {
                        group.child(div().py(px(9.)).text_color(color(theme::FAINT)).child(
                            if live {
                                "没有运行中的子智能体"
                            } else {
                                "还没有结束的子智能体"
                            },
                        ))
                    })
                    .children(rows),
            );
        }
        div()
            .id("agents-overview")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(list)
            .into_any_element()
    }

    fn render_agent(
        &self,
        turn: u64,
        index: usize,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(session) = self.focused_session(cx) else {
            return div().into_any_element();
        };
        let Some(team) = session.read(cx).development_log.get(&turn).cloned() else {
            return div().into_any_element();
        };
        let progress = &team.progress;
        let member = &team.members[index];
        let name = progress.name(index);
        let model = member
            .read(cx)
            .model(cx)
            .map(|m| if m.name.is_empty() { m.id } else { m.name })
            .unwrap_or_default();
        let phase = match progress.last(index) {
            Some("开始工作") | None => "运行中",
            Some("未完成") => "失败",
            Some(value) => value,
        };
        let head = h_flex()
            .flex_none()
            .gap(px(8.))
            .px(px(14.))
            .h(px(46.))
            .border_b_1()
            .border_color(color(theme::LINE_SOFT))
            .child(
                icon_button("agent-back", Lucide::ArrowLeft, 28.)
                    .test_support()
                    .role(Role::Button)
                    .tab_index(0)
                    .aria_label("返回子智能体总览")
                    .focus_visible(|style| style.bg(color(theme::HOVER)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show_dock_tab(ReviewTab::Agents, window, cx)
                    })),
            )
            .child(mark(progress, index, 16.))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(color(theme::TEXT))
                    .child(name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .text_ellipsis()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(color(theme::MUTED))
                    .text_size(px(12.))
                    .child(if model.is_empty() { phase.to_owned() } else { format!("{phase} · {model}") }),
            );
        let mut rows = Transcript::default();
        let mut round = 0;
        let mut delivered_checks = 0;
        let mut checks = progress
            .checks
            .iter()
            .filter(|(i, _)| *i == index)
            .peekable();
        let detail = |id, slot, entry, window: &mut Window, cx: &Context<Self>| {
            let key = (member.entity_id(), id, slot);
            let state = self.dock.disclosures.get(&key).copied();
            timeline::relay_row(
                format!("agent-relay-{}-{id}-{slot}", member.entity_id().as_u64()),
                entry,
                state,
                window,
                cx,
                cx.listener(move |this, _, _, cx| {
                    let state = this
                        .dock
                        .disclosures
                        .entry(key)
                        .or_insert((false, Instant::now()));
                    *state = (!state.0, Instant::now());
                    cx.notify();
                }),
            )
        };
        let mut recipients = Vec::new();
        let mut to_team = false;
        let inbox = progress.inbox.get(index);
        let mut item_index = 0;
        while let Some(item) = member.read(cx).items.get(item_index) {
            let row = item_index;
            item_index += 1;
            match &item.kind {
                ItemKind::User { .. } => {
                    recipients.clear();
                    if let Some(messages) = inbox.and_then(|list| list.get(round)) {
                        for (slot, message) in messages.iter().enumerate() {
                            let from =
                                message.from.map_or("主智能体".into(), |i| progress.name(i));
                            if message.kind == "提问" {
                                recipients.push(from.clone());
                            }
                            // Keep the destination through intervening peer questions.
                            match message.kind.as_str() {
                                "派发任务" | "返工" => {
                                    to_team = progress.initial_count > 1
                                        && index < progress.initial_count
                                        && message.kind != "返工";
                                }
                                "交叉审查" | "协调" => to_team = false,
                                _ => {}
                            }
                            let text = &message.text;
                            match (message.from, message.kind.as_str()) {
                                (None, "独立验证") => {
                                    checks.next_if(|(_, check)| check == text);
                                    delivered_checks += 1;
                                    rows.step(detail(
                                        0,
                                        delivered_checks,
                                        verification(text),
                                        window,
                                        cx,
                                    ));
                                }
                                (
                                    None,
                                    "派发任务" | "返工" | "协调" | "重新提交" | "回复" | "提问",
                                ) => {
                                    rows.message(assignment(&name, text));
                                }
                                (_, kind) => {
                                    let title = match kind {
                                        "提问" => format!("{from}发来提问"),
                                        "回复" => format!("{from}发来回复"),
                                        "交叉审查" => format!("{from}发来审查意见"),
                                        _ => format!("{from} · {kind}"),
                                    };
                                    rows.step(detail(
                                        item.id,
                                        slot,
                                        Relay::peer(title, text.clone()),
                                        window,
                                        cx,
                                    ));
                                }
                            }
                        }
                    }
                    round += 1;
                }
                ItemKind::Assistant { text, .. } if text.trim().is_empty() => continue,
                ItemKind::Assistant { .. } if progress.delegated => {
                    if let Some(node) = timeline::member_row(member, row, width < 520., window, cx) {
                        rows.message(node);
                    }
                }
                ItemKind::Assistant { text, streaming } => {
                    let parsed = Proposal::parse(text);
                    let (_, body) = crate::crew::call::split_progress(text);
                    let structured = body.starts_with('{') || body.starts_with("```json");
                    if let Ok(proposal) = parsed {
                        if let Some(ask) = proposal.ask.as_ref()
                            && let Ok(to) = ask.recipient(index, team.members.len())
                        {
                            rows.step(detail(
                                item.id,
                                0,
                                Relay::peer(
                                    format!("向{}提问", progress.name(to)),
                                    ask.question.clone(),
                                ),
                                window,
                                cx,
                            ));
                        }
                        if proposal.edits().next().is_some() {
                            rows.step(timeline::proposal_row(member, row, &proposal, cx));
                        }
                        if proposal.ask.is_none() {
                            let target = if to_team { "全组" } else { "主智能体" };
                            if !proposal.message.trim().is_empty() {
                                rows.step(detail(
                                    item.id,
                                    0,
                                    Relay::report(target, proposal.message),
                                    window,
                                    cx,
                                ));
                            }
                        } else if !proposal.message.is_empty() {
                            rows.message(
                                div()
                                    .text_size(px(14.5))
                                    .text_color(color(theme::TEXT))
                                    .child(proposal.message)
                                    .into_any_element(),
                            );
                        }
                    } else if structured && !*streaming && recipients.is_empty() {
                        if let Err(error) = parsed {
                            rows.step(detail(
                                item.id,
                                0,
                                Relay::report("主智能体", error).summary("未完成"),
                                window,
                                cx,
                            ));
                        }
                    } else if *streaming && structured {
                        rows.step(timeline::live_status(
                            ("agent-proposal-pending", item.id),
                            "正在整理修改",
                        ));
                    } else if !recipients.is_empty() && !*streaming {
                        rows.step(detail(
                            item.id,
                            0,
                            Relay::peer(format!("回复{}", recipients.join("、")), text.clone()),
                            window,
                            cx,
                        ));
                    } else {
                        if let Some(node) =
                            timeline::member_row(member, row, width < 520., window, cx)
                        {
                            rows.message(node);
                        }
                    }
                }
                ItemKind::Tool(_) | ItemKind::Notice { .. } => {
                    if let Some(node) = timeline::member_row(member, row, width < 520., window, cx)
                    {
                        rows.step(node);
                    }
                }
                _ => {}
            }
        }
        // A final check (including a resumed single developer) has no next
        // dispatch to carry its result. Show it once, in the same format.
        for (n, (_, text)) in checks.enumerate() {
            rows.step(detail(
                0,
                delivered_checks + n + 1,
                verification(text),
                window,
                cx,
            ));
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .child(head)
            .child(
                div()
                    .id("agent-transcript")
                    .test_support()
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.dock.scrolls[&(turn, index)])
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(760.))
                            .mx_auto()
                            .px(px(
                                (f32::from(window.viewport_size().width) * 0.02).clamp(16., 32.)
                            ))
                            .pt(px(22.))
                            .pb(px(40.))
                            .children(rows.nodes),
                    ),
            )
            .into_any_element()
    }
}

use timeline::Relay;

#[derive(Default)]
struct Transcript {
    nodes: Vec<AnyElement>,
    previous_step: bool,
}

impl Transcript {
    fn step(&mut self, node: AnyElement) {
        self.push(node, true);
    }
    fn message(&mut self, node: AnyElement) {
        self.push(node, false);
    }
    fn push(&mut self, node: AnyElement, step: bool) {
        let gap = if self.nodes.is_empty() {
            0.
        } else if self.previous_step && step {
            9.
        } else {
            14.
        };
        self.nodes.push(
            v_flex()
                .flex_none()
                .w_full()
                .mt(px(gap))
                .child(node)
                .into_any_element(),
        );
        self.previous_step = step;
    }
}

fn assignment(name: &str, text: &str) -> AnyElement {
    let task = text.trim_start_matches(format!("{name}：").as_str()).trim();
    v_flex()
        .w_full()
        .items_end()
        .gap(px(5.))
        .child(
            div()
                .pr(px(6.))
                .text_size(px(12.))
                .text_color(color(theme::MUTED))
                .child("主智能体"),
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
                .child(if task.is_empty() { text } else { task }.to_owned()),
        )
        .into_any_element()
}

fn verification(text: &str) -> Relay {
    let line = text.lines().next().unwrap_or("");
    let summary = if line.ends_with(" 通过") {
        text.lines()
            .find_map(|s| {
                s.strip_prefix("Ran ")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .map(|n| format!("{n} 项测试通过"))
            .unwrap_or_else(|| "通过".into())
    } else if line.ends_with(" 失败") {
        "未通过".into()
    } else if line.ends_with("已停止或超时") {
        "已停止或超时".into()
    } else {
        "未完成".into()
    };
    Relay {
        icon: Lucide::Terminal,
        title: "独立验证".into(),
        summary,
        text: text.to_owned(),
    }
}

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn grouped_reads_leave_one_transcript_gap(cx: &mut gpui_kit::TestAppContext) {
    use super::ui_tests::{fixture_window, palette_host};
    use agent_core::Record;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1840.), px(1000.)));
    let mut records = Vec::new();
    for count in [2, 4] {
        for i in 0..=count {
            let id = format!("{count}-{i}");
            let (name, args) = if i == count {
                ("Task", json!({"subagent_type":"审查","prompt":"检查"}))
            } else {
                ("read", json!({"path":format!("{i}.py")}))
            };
            records.push(Record::In {
                at: 1,
                frame: json!({
                    "type":"tool_execution_start","toolCallId":id,"toolName":name,"args":args
                }),
            });
            records.push(Record::In {
                at: 2,
                frame: json!({
                    "type":"tool_execution_end","toolCallId":id,"toolName":name,"isError":false,
                    "result":{"content":[{"type":"text","text":"ok"}]}
                }),
            });
        }
    }
    let ids = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let member = cx.new(|cx| Session::member(cwd.path().into(), AgentKind::Pi, None, cx));
        let ids = member.update(cx, |s, cx| {
            s.apply_records_for_test(&records, false, cx);
            s.items
                .iter()
                .filter(|i| matches!(i.kind, ItemKind::Tool(_)))
                .map(|i| i.id)
                .collect::<Vec<_>>()
        });
        session.update(cx, |s, cx| {
            s.development_log.insert(
                42,
                Team {
                    progress: Rc::new(Progress {
                        tasks: vec!["分页边界".into()],
                        ..Default::default()
                    }),
                    members: vec![member],
                },
            );
            cx.notify();
        });
        workspace.update(cx, |w, cx| {
            w.sync_agent_tabs(cx);
            w.show_dock_tab(ReviewTab::Member(42, 0), window, cx);
        });
        ids
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        for (first, next) in [(0, 2), (3, 7)] {
            let reads = window.find(("step-group", ids[first])).bounds();
            let next_step = window.find(("subagent-step", ids[next])).bounds();
            assert_eq!(next_step.top() - reads.bottom(), px(9.));
        }
    });
}

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn report_folds_are_independent_and_survive_tab_switches(cx: &mut gpui_kit::TestAppContext) {
    use super::ui_tests::{fixture_window, palette_host};
    use crate::crew::development::Dispatch;
    use agent_core::Record;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let incoming = |frame| Record::In { at: 2, frame };
    let answer = json!({
        "message": "分页切片上界改为 min(offset + size, len(items))，末页已修复。请复测末页。",
        "edits": [{"path":"page.py","before":"size-1","after":"size"}]
    })
    .to_string();
    let streaming = [
        Record::Out {
            at: 1,
            frame: json!({"type":"prompt","message":"system protocol"}),
        },
        incoming(json!({"type":"agent_start"})),
        incoming(
            json!({"type":"message_start","message":{"role":"user","content":"system protocol"}}),
        ),
        incoming(json!({"type":"message_start","message":{"role":"assistant","content":[]}})),
        incoming(json!({"type":"message_update","assistantMessageEvent":{
            "type":"text_delta","contentIndex":0,"delta":"{\"edits\":["
        }})),
    ];
    let completed = [
        incoming(
            json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":answer}],"stopReason":"stop"}}),
        ),
        incoming(json!({"type":"agent_end","messages":[]})),
        incoming(json!({"type":"agent_settled","aborted":false})),
    ];
    let (member, id) = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let member = cx.new(|cx| Session::member(cwd.path().into(), AgentKind::Pi, None, cx));
        member.update(cx, |s, cx| s.apply_records_for_test(&streaming, false, cx));
        let id = member
            .read(cx)
            .items
            .iter()
            .find(|i| matches!(&i.kind, ItemKind::Assistant { streaming: true, .. }))
            .unwrap()
            .id;
        session.update(cx, |s, cx| {
            s.development_log.insert(
                42,
                Team {
                    members: vec![member.clone()],
                    progress: Rc::new(Progress {
                        tasks: vec!["分页".into()],
                        initial_count: 1,
                        inbox: vec![vec![vec![Dispatch {
                            from: None,
                            kind: "派发任务".into(),
                            text: "分页：修复末页".into(),
                        }]]],
                        checks: vec![(0, "python3 -m unittest 通过\nRan 2 tests".into())],
                        ..Default::default()
                    }),
                },
            );
            cx.notify();
        });
        workspace.update(cx, |w, cx| {
            w.sync_agent_tabs(cx);
            w.show_dock_tab(ReviewTab::Member(42, 0), window, cx);
        });
        (member, id)
    });
    let entity = member.entity_id().as_u64();
    let pending = ("agent-proposal-pending", id);
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(pending).bounds().size.height, px(22.));
        assert!(window.try_find(("agent-proposal", id)).is_none());
        member.update(cx, |s, cx| s.apply_records_for_test(&completed, false, cx));
    });
    let report = SharedString::from(format!("agent-relay-{entity}-{id}-0"));
    let detail = SharedString::from(format!("{report}-detail"));
    let check = SharedString::from(format!("agent-relay-{entity}-0-1"));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(pending).is_none());
        assert!(window.find(report.clone()).visible());
        assert!(window.try_find(detail.clone()).is_none());
        window.click(report.clone(), cx);
        window.render_frame(cx);
        assert!(window.find(detail.clone()).visible());
        assert!(
            window
                .try_find(SharedString::from(format!("{check}-detail")))
                .is_none()
        );
        window.click(("agent-proposal", id), cx);
        window.render_frame(cx);
        assert!(window.find(detail.clone()).visible());
        workspace.update(cx, |w, cx| w.show_dock_tab(ReviewTab::Agents, window, cx));
        window.render_frame(cx);
        workspace.update(cx, |w, cx| {
            w.show_dock_tab(ReviewTab::Member(42, 0), window, cx)
        });
        window.render_frame(cx);
        assert!(window.find(detail.clone()).visible());
    });
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let panel = window.find("agent-transcript").bounds();
        let header = window.find(report.clone()).bounds();
        let body = window.find(detail.clone()).bounds();
        assert!(panel.size.width < px(500.));
        assert!(header.right() <= panel.right() && body.right() <= panel.right());
        assert!(header.bottom() <= body.top());
        assert!(body.bottom() <= window.find(check.clone()).bounds().top());
        window.click(report, cx);
        window.render_frame(cx);
        assert!(window.try_find(detail).is_none());
        assert!(window.find(check).visible());
    });
}

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn delegation_rows_survive_grouping_and_open_their_own_members(cx: &mut gpui_kit::TestAppContext) {
    use super::ui_tests::{fixture_window, palette_host};
    use agent_core::Record;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1100.), px(980.)));
    let tool = |id: &str, name: &str, args| Record::In {
        at: 2,
        frame: json!({"type":"tool_execution_start","toolCallId":id,"toolName":name,"args":args}),
    };
    let (first, second) = window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let members = ["A", "B", "C"].map(|_| {
            cx.new(|cx| Session::delegate(cwd.path().into(), AgentKind::Pi, None, cx))
        });
        session.update(cx, |s, cx| {
            let batch = uuid::Uuid::new_v4();
            // Reversed arrival, before the provider reports the tool row.
            for i in [1, 0] {
                s.track_delegate(&json!({"batch":batch,"count":2,"index":i+1,"task":(["接口","界面"][i])}),
                    Some(members[i].clone()), cx);
            }
            s.apply_records_for_test(&[
                Record::Out { at:1, frame:json!({"type":"prompt","message":"检查项目"}) },
                Record::In { at:1, frame:json!({"type":"agent_start"}) },
                tool("read", "read", json!({"path":"README"})),
                tool("first", "mcp__dolina_crew__delegate_tasks", json!({"tasks":["接口","界面"]})),
                tool("shell", "bash", json!({"command":"ls"})),
                tool("second", "mcp__dolina-crew__delegate_tasks", json!({"tasks":["复核"]})),
            ], false, cx);
            s.track_delegate(&json!({"batch":uuid::Uuid::new_v4(),"count":1,"index":1,"task":"复核"}),
                Some(members[2].clone()), cx);
            for phase in ["正在启动", "正在回答", "正在查看材料", "正在回答"] {
                s.delegate_phase(&members[0], phase, cx);
            }
            s.delegate_phase(&members[0], "已完成", cx);
            s.delegate_phase(&members[1], "等待确认", cx);
            s.delegate_phase(&members[2], "已停止", cx);
            assert_eq!(s.development_log.len(), 2);
            let (&first, team) = s.development_log.first_key_value().unwrap();
            assert_eq!(team.members, members[..2]);
            assert_eq!(team.progress.last(1), Some("等待确认"));
            assert_ne!(team.progress.motifs[0], team.progress.motifs[1]);
            let (&second, solo) = s.development_log.last_key_value().unwrap();
            assert!(solo.progress.failed);
            assert_eq!(solo.members, members[2..]);
            for id in [first, second] {
                assert!(timeline::step_group::locate(s, s.index_of(id).unwrap()).is_none());
            }
            (first, second)
        })
    });
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find(("agent-event", 1usize)).visible());
        assert!(w.try_find(("agent-event", 2usize)).is_none());
        assert!(w.find(("agent-note", 1usize)).visible());
        w.click(("agent-log", first), cx);
        w.render_frame(cx);
        assert!(w.try_find(("agent-events", first)).is_none());
        assert!(w.find(("agent-events", second)).visible());
        w.click(("agent-overview", first), cx);
    });
    window.run_until_parked();
    for (id, i) in [(first, 1), (second, 0)] {
        window.update(|w, cx| {
            w.render_frame(cx);
            assert!(w.find("agents-overview").visible());
            w.click(format!("agent-{id}-{i}"), cx);
            w.render_frame(cx);
            assert!(w.find("agent-transcript").visible());
            assert!(w.find(format!("review-tab-{id}-{i}")).visible());
            w.click("agent-back", cx);
        });
        window.run_until_parked();
    }
    window.update(|w, cx| w.click("close-review", cx));
    window.simulate_resize(gpui_kit::size(px(1720.), px(980.)));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find(("agent-overview", first)).visible());
        w.click("card-subagents", cx);
    });
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find("agents-overview").visible());
    });
}
