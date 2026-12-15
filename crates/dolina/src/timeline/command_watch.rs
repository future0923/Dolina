use super::*;
use crate::session::command_watch::{Action, Phase, Watch};

fn button(session: &Entity<Session>, id: u64, start: Instant, action: Action) -> AnyElement {
    let (key, label) = match action {
        Action::Wait => ("command-wait", "继续等待"),
        Action::Stop => ("command-stop", "停止命令"),
        Action::Ask => ("command-ask", "停止本轮…"),
        Action::Back => ("command-back", "取消"),
        Action::Turn => ("command-turn", "停止本轮"),
    };
    let source = session.clone();
    let activate = move |window: &mut Window, cx: &mut App| {
        source.update(cx, |s, cx| s.command_action(id, start, action, window, cx));
    };
    let keyboard = activate.clone();
    let ghost = matches!(action, Action::Wait | Action::Back);
    let danger = matches!(action, Action::Stop | Action::Turn);
    let clear = gpui_kit::transparent_black();
    h_flex()
        .id((key, id))
        .test_support()
        .role(Role::Button)
        .tab_index(0)
        .aria_label(label)
        .flex_none()
        .whitespace_nowrap()
        .justify_center()
        .h(px(28.))
        .px(px(10.))
        .rounded(px(8.))
        .text_size(px(12.5))
        .cursor_pointer()
        .border_1()
        .bg(if ghost { clear } else { color(theme::RAISED) })
        .border_color(if ghost { clear } else { color(theme::LINE) })
        .text_color(color(if danger {
            theme::RED
        } else if ghost {
            theme::MUTED
        } else {
            theme::TEXT_2
        }))
        .hover(move |style| {
            if danger {
                style
                    .bg(theme::alpha(theme::RED, 0.08))
                    .border_color(theme::alpha(theme::RED, 0.35))
            } else {
                style.bg(color(theme::HOVER))
            }
        })
        .focus_visible(|style| style.border_color(color(theme::ACCENT)).bg(theme::alpha(theme::ACCENT, 0.12)))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            activate(window, cx);
        })
        .on_key_down(move |event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                keyboard(window, cx);
            }
        })
        .child(label)
        .into_any_element()
}

pub(super) fn cue(session: &Entity<Session>, index: usize, narrow: bool, window: &mut Window, cx: &App) -> Option<AnyElement> {
    let state = session.read(cx);
    let row = state.items.get(index)?;
    let watch = row.watch.as_deref()?;
    let ItemKind::Tool(tool) = &row.kind else { return None };
    let single = watch.single();
    let stop = if single { Action::Stop } else { Action::Ask };
    let description;
    let (headline, detail, actions): (_, _, &[Action]) = match watch.phase {
        Phase::Live if single => ("仅停止这条命令，本轮可以继续", "", &[stop]),
        Phase::Live | Phase::Ended => return None,
        Phase::Late => {
            let title = if tool.output.is_empty() {
                "这条命令还没有输出"
            } else {
                "超过 1 分钟没有新输出"
            };
            description = if single {
                "只停止这条命令，智能体可以继续本轮。".to_string()
            } else {
                format!("{} 只能停止整轮，其他操作也会中断。", state.agent.descriptor().label)
            };
            (title, description.as_str(), &[Action::Wait, stop])
        }
        Phase::Wait => ("继续运行，2 分钟后再提醒", "", &[stop]),
        Phase::Confirm => (
            "停止本轮？",
            "本轮还在进行的操作将一并中断。保留对话和已有改动。",
            &[Action::Back, Action::Turn],
        ),
        Phase::Stopping => ("正在等待命令退出…", "收到确认后更新状态。", &[]),
        Phase::Ending => ("正在等待本轮结束…", "收到确认后更新状态。", &[]),
        Phase::Unknown if watch.elapsed.is_some() => ("尚未确认命令是否停止", "暂不重试。", &[]),
        Phase::Unknown => ("尚未确认命令是否停止", "仍在等待引擎回应，暂不重试。", &[Action::Ask]),
        Phase::Timeout => (
            "搜索达到 30 秒限时，已停止",
            if tool.output.is_empty() {
                "智能体会收到超时原因。"
            } else {
                "保留了部分输出。智能体会收到超时原因。"
            },
            &[],
        ),
        Phase::Stopped => ("已按你的要求停止这条命令", "本轮仍可继续。", &[]),
    };
    let attention = watch.attention();
    let glyph = match watch.phase {
        Phase::Stopped => Lucide::CircleCheck,
        Phase::Confirm | Phase::Unknown => Lucide::TriangleAlert,
        _ => Lucide::Clock,
    };
    let opacity = if cx.reduce_motion() {
        1.
    } else {
        entrance(Some(watch.changed), Duration::from_millis(160), window, cx)
    };
    let copy = h_flex()
        .items_start()
        .gap(px(9.))
        .min_w_0()
        .when(!narrow, |d| d.flex_1())
        .when(narrow, |d| d.w_full())
        .child(
            icon(glyph)
                .size(px(16.))
                .mt(px(2.))
                .text_color(color(if attention { theme::ACCENT_TEXT } else { theme::MUTED })),
        )
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap(px(2.))
                .child(div().font_weight(FontWeight::MEDIUM).child(headline))
                .when(!detail.is_empty(), |v| {
                    v.child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child(detail.to_owned()))
                }),
        );
    Some(
        h_flex()
            .id(("command-cue", row.id))
            .test_support()
            .track_focus(&watch.focus)
            .tab_stop(false)
            .opacity(opacity)
            .min_w_0()
            .flex_wrap()
            .gap(px(10.))
            .text_size(px(13.))
            .line_height(relative(1.55))
            .text_color(color(theme::TEXT))
            .ml(px(if narrow { 0. } else { 24. }))
            .mb(px(2.))
            .mt(px(if attention { 9. } else { 5. }))
            .when(attention, |d| {
                d.px(px(if narrow { 10. } else { 13. }))
                    .py(px(if narrow { 10. } else { 11. }))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme::alpha(theme::ACCENT, 0.25))
                    .bg(theme::alpha(theme::ACCENT, 0.065))
            })
            .child(copy)
            .when(!actions.is_empty(), |d| {
                d.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .ml_auto()
                        .justify_end()
                        .children(actions.iter().map(|a| button(session, row.id, watch.start, *a))),
                )
            })
            .into_any_element(),
    )
}

impl Watch {
    fn attention(&self) -> bool {
        matches!(self.phase, Phase::Late | Phase::Confirm | Phase::Timeout | Phase::Unknown)
    }
    pub(super) fn label(&self) -> &'static str {
        match self.phase {
            Phase::Unknown => "停止待确认",
            Phase::Stopped => "已停止",
            Phase::Timeout => "已超时",
            Phase::Stopping | Phase::Ending => "正在停止",
            Phase::Ended => "本轮已停止",
            _ => "正在运行",
        }
    }
    pub(super) fn timing(&self, narrow: bool) -> AnyElement {
        let seconds = self.elapsed.unwrap_or_else(|| self.start.elapsed()).as_secs();
        let time = if seconds >= 60 {
            format!("{} 分 {} 秒", seconds / 60, seconds % 60)
        } else {
            format!("{seconds} 秒")
        };
        h_flex()
            .flex_none()
            .ml_auto()
            .gap(px(6.))
            .text_size(px(if narrow { 12. } else { 12.5 }))
            .text_color(color(if self.attention() { theme::ACCENT_TEXT } else { theme::MUTED }))
            .child(time)
            .into_any_element()
    }
}
