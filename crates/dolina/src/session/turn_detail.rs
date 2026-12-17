//! What happened in each turn: shown under the turn's last row, folded to one line.

use std::time::{Duration, Instant};

use agent_core::{ItemKind, ToolStatus, TurnSummary};
use gpui_kit::Context;

use super::Session;

/// The line under a turn's last row.
pub(crate) enum TurnTail {
    /// The turn is under way and nothing else on screen says what it waits for.
    Live { label: String, elapsed: Option<Duration> },
    Done(TurnDetail),
}

pub(crate) struct TurnDetail {
    pub user: u64,
    pub summary: TurnSummary,
    pub sent_at: Option<u64>,
    pub attachments: Vec<String>,
    pub tools: Vec<TurnTool>,
    pub thoughts: usize,
    pub replies: usize,
    pub open: bool,
    pub toggled: Option<Instant>,
}

pub(crate) struct TurnTool {
    pub title: String,
    pub status: ToolStatus,
    pub duration_ms: Option<u64>,
}

impl Session {
    /// The live or finished turn line to draw under row `index`, if that row ends a turn.
    pub(crate) fn turn_tail(&self, index: usize) -> Option<TurnTail> {
        if self.group.is_some() || self.loading { return None; }
        let last = index + 1 == self.items.len();
        if !last && !matches!(self.items.get(index + 1)?.kind, ItemKind::User { .. }) { return None; }
        let user = self.items[..=index].iter().rposition(|item| matches!(item.kind, ItemKind::User { .. }))?;
        // While a new message waits for its agent, its own row carries the wait.
        if last && self.status() != super::Status::Idle && !self.launch_row() {
            let key = self.wait_key();
            return self.live_label().map(|label| TurnTail::Live {
                elapsed: self.wait_since.as_ref().filter(|(since, _)| Some(since) == key.as_ref()).map(|(_, at)| at.elapsed()),
                label,
            });
        }
        let user_item = &self.items[user];
        let summary = *self.state().turn_of(user_item.id)?;
        let mut detail = TurnDetail {
            user: user_item.id,
            summary,
            sent_at: user_item.sent_at,
            attachments: user_item.attachments.iter().map(|file| file.name().to_owned()).collect(),
            tools: Vec::new(),
            thoughts: 0,
            replies: 0,
            open: self.turn_details.contains(&user_item.id),
            toggled: self.turn_toggled.filter(|(id, _)| *id == user_item.id).map(|(_, at)| at),
        };
        for item in &self.items[user + 1..=index] {
            match &item.kind {
                ItemKind::Tool(tool) => detail.tools.push(TurnTool {
                    title: crate::timeline::tool_activity(tool),
                    status: tool.status,
                    duration_ms: tool.duration_ms,
                }),
                ItemKind::Reasoning { text, .. } if !text.trim().is_empty() => detail.thoughts += 1,
                ItemKind::Assistant { text, .. } if !text.trim().is_empty() => detail.replies += 1,
                _ => {}
            }
        }
        Some(TurnTail::Done(detail))
    }

    /// What the running turn waits for, when no row already shows it.
    fn live_label(&self) -> Option<String> {
        if self.scheduled.is_some() { return Some("等待并发名额".into()); }
        if self.pending_launch.is_some() || !self.runner.has_process() {
            return Some(format!("正在启动 {}", self.descriptor().label));
        }
        if self.status() != super::Status::Running { return None; }
        match &self.items.last()?.kind {
            ItemKind::User { .. } => Some("等待模型回复".into()),
            ItemKind::Tool(tool) if matches!(tool.status, ToolStatus::Running | ToolStatus::Pending | ToolStatus::AwaitingApproval) => None,
            ItemKind::Reasoning { streaming: true, .. } | ItemKind::Assistant { streaming: true, .. } => None,
            ItemKind::Question(question) if question.answer.is_none() => None,
            _ => Some("等待模型继续".into()),
        }
    }

    pub(crate) fn toggle_turn_detail(&mut self, user: u64, cx: &mut Context<Self>) {
        if !self.turn_details.remove(&user) { self.turn_details.insert(user); }
        let started = Instant::now();
        self.turn_toggled = Some((user, started));
        let Some(row) = self.turn_end_row(user) else { return };
        self.changed_rows.insert(row);
        self.finish_frame(cx);
        cx.notify();
        if cx.reduce_motion() { return; }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(super::FRAME).await;
            if !this.update(cx, |this, cx| {
                if this.turn_toggled != Some((user, started)) { return false; }
                let Some(row) = this.turn_end_row(user) else { return false; };
                this.changed_rows.insert(row);
                this.finish_frame(cx);
                cx.notify();
                started.elapsed() < crate::timeline::HANDOFF_EXPAND
            }).unwrap_or(false) { break; }
        }).detach();
    }

    fn turn_end_row(&self, user: u64) -> Option<usize> {
        let start = self.index_of(user)?;
        let next = self.items[start + 1..].iter().position(|item| matches!(item.kind, ItemKind::User { .. }));
        Some(next.map_or(self.items.len() - 1, |offset| start + offset))
    }

    /// Rows whose turn line appears, changes height or goes away need measuring again.
    pub(super) fn mark_turn_rows(&mut self) {
        // Each wait counts from when it began, not from the start of the turn.
        let key = self.wait_key();
        if key.as_ref() != self.wait_since.as_ref().map(|(since, _)| since) {
            self.wait_since = key.map(|key| (key, Instant::now()));
        }
        let live = (self.status() != super::Status::Idle).then(|| self.items.len().checked_sub(1)).flatten();
        let marks = (live, self.state().turns.len(), self.live_label().is_some());
        if marks == self.turn_marks { return; }
        self.changed_rows.extend(self.turn_marks.0);
        self.changed_rows.extend(self.items.len().checked_sub(1));
        self.turn_marks = marks;
    }

    /// The wait line together with the row it follows, so a wait after each step starts over.
    fn wait_key(&self) -> Option<(String, Option<u64>)> {
        self.live_label().map(|label| (label, self.items.last().map(|item| item.id)))
    }
}
