//! The state of a conversation that is not part of the item list: the
//! composer's mode, model and effort, context use, the queue, turn timings.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agent::PermissionMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 7] =
        [Effort::Off, Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max];

    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Off => "off",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "input", skip_serializing_if = "Vec::is_empty")]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_efforts: Vec<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<Effort>,
    #[serde(default)]
    pub context_window: u64,
    /// US dollars per million tokens.
    #[serde(default)]
    pub cost: ModelCost,
}

impl ModelInfo {
    /// Agents report a placeholder with provider `unknown` when no model is configured.
    pub fn is_configured(&self) -> bool {
        !self.provider.is_empty() && self.provider != "unknown"
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub tokens: Option<u64>,
    #[serde(default)]
    pub context_window: u64,
    pub percent: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTotals {
    #[serde(default)]
    pub input: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
    #[serde(default)]
    pub cache_read: Option<u64>,
    #[serde(default)]
    pub cache_write: Option<u64>,
    #[serde(default)]
    pub total: Option<u64>,
}

/// Totals for the whole conversation, as the agent reports them.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub tokens: TokenTotals,
    #[serde(default)]
    pub cost: Option<f64>,
    pub context_usage: Option<ContextUsage>,
}

impl TokenTotals {
    /// Preserve the difference between a measured zero and an absent field.
    pub fn add(field: &mut Option<u64>, reported: Option<u64>) {
        if let Some(value) = reported {
            *field = Some(field.unwrap_or_default().saturating_add(value));
        }
    }

    pub fn estimate(&self, price: ModelCost) -> Option<f64> {
        if price.input <= 0. || price.output <= 0. { return None; }
        let value = self.input? as f64 * price.input + self.output? as f64 * price.output
            + self.cache_read? as f64 * price.cache_read + self.cache_write? as f64 * price.cache_write;
        (value.is_finite() && value >= 0.).then_some(value / 1_000_000.)
    }
}

/// Messages waiting for the running turn: steering goes in mid-turn, follow-ups after it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Queue {
    #[serde(default)]
    pub steering: Vec<String>,
    #[serde(default, rename = "followUp")]
    pub follow_up: Vec<String>,
}

/// A command the agent itself offers, typed as `/name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    pub name: String,
    pub description: String,
    /// What to type after the name, where the agent says.
    pub hint: Option<String>,
}

/// Token use of one finished reply.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ReplyUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
}

/// Timing of the turn in progress. Times are record times in Unix
/// milliseconds, so a replayed log measures the same turn the same way.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveTurn {
    started_at: u64,
    first_token: Option<u64>,
    /// Time spent receiving tokens in finished messages.
    streamed: u64,
    stream_started: Option<u64>,
    /// Output tokens of finished messages in this turn.
    output: u64,
    /// Output tokens of the message being streamed.
    message_output: u64,
    message_chars: usize,
    input: u64,
    cache_read: u64,
}

impl LiveTurn {
    pub fn new(at: u64) -> Self {
        LiveTurn {
            started_at: at,
            first_token: None,
            streamed: 0,
            stream_started: None,
            output: 0,
            message_output: 0,
            message_chars: 0,
            input: 0,
            cache_read: 0,
        }
    }

    pub fn elapsed(&self, now: u64) -> Duration {
        Duration::from_millis(now.saturating_sub(self.started_at))
    }

    pub fn first_token(&self) -> Option<Duration> {
        self.first_token.map(Duration::from_millis)
    }

    pub fn output_tokens(&self) -> u64 {
        // Providers that report usage only at the end get a rough estimate while streaming.
        let streaming = if self.message_output > 0 { self.message_output } else { (self.message_chars / 3) as u64 };
        self.output + streaming
    }

    fn streaming_time(&self, now: u64) -> u64 {
        self.streamed + self.stream_started.map_or(0, |start| now.saturating_sub(start))
    }

    /// Output tokens per second, counting only time spent receiving tokens.
    pub fn tokens_per_second(&self, now: u64) -> Option<f64> {
        let seconds = self.streaming_time(now) as f64 / 1000.;
        let tokens = self.output_tokens();
        (seconds > 0.3 && tokens > 0).then(|| tokens as f64 / seconds)
    }

    pub fn token_arrived(&mut self, at: u64) {
        if self.first_token.is_none() {
            self.first_token = Some(at.saturating_sub(self.started_at));
        }
        if self.stream_started.is_none() {
            self.stream_started = Some(at);
        }
    }

    pub fn add_chars(&mut self, chars: usize) {
        self.message_chars += chars;
    }

    pub fn set_message_output(&mut self, tokens: u64) {
        self.message_output = tokens;
    }

    pub fn message_finished(&mut self, at: u64, usage: Option<ReplyUsage>) {
        if let Some(start) = self.stream_started.take() {
            self.streamed += at.saturating_sub(start);
        }
        match usage {
            Some(usage) => {
                self.output += usage.output;
                self.input += usage.input;
                self.cache_read += usage.cache_read;
            }
            None => self.output += (self.message_chars / 3) as u64,
        }
        self.message_output = 0;
        self.message_chars = 0;
    }

    pub fn summary(&self, at: u64) -> TurnSummary {
        let prompt = self.input + self.cache_read;
        TurnSummary {
            first_token: self.first_token(),
            total: self.elapsed(at),
            tokens_per_second: self.tokens_per_second(at),
            cache_hit: (prompt > 0).then(|| self.cache_read as f64 / prompt as f64 * 100.),
            input: prompt,
            output: self.output_tokens(),
        }
    }
}

/// How the last finished turn went.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnSummary {
    pub first_token: Option<Duration>,
    pub total: Duration,
    pub tokens_per_second: Option<f64>,
    pub cache_hit: Option<f64>,
    /// Prompt tokens including cache reads.
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Running,
    /// An approval or a question waits for the user.
    Waiting,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatState {
    pub mode: PermissionMode,
    /// None until the agent reports one or the user picks one.
    pub model: Option<ModelInfo>,
    pub effort: Option<Effort>,
    pub stats: Option<Stats>,
    pub auto_compaction: bool,
    pub reported_auto_compaction: Option<(bool, Option<u64>)>,
    pub context_after_compaction: bool,
    pub queue: Queue,
    /// The agent's name for the conversation, or its first message.
    pub title: Option<String>,
    /// The agent's own session: pi's session file, Codex's thread id.
    pub session_ref: Option<String>,
    pub provider_session_id: Option<String>,
    /// Set only by a native runtime state response, not by a requested target.
    pub native_confirmed: bool,
    /// The agent's own slash commands, where it reports them.
    pub commands: Vec<AgentCommand>,
    /// A turn is starting or under way.
    pub running: bool,
    pub compacting: bool,
    /// The agent has reported its model and usage since the conversation opened.
    pub synced: bool,
    pub live: Option<LiveTurn>,
    pub last_turn: Option<TurnSummary>,
    /// Each finished turn, under the user message that started it.
    pub turns: Vec<(crate::model::ItemId, TurnSummary)>,
}

impl ChatState {
    /// Keeps a finished turn as the last one and under the user message that started it.
    pub fn finish_turn(&mut self, items: &[crate::model::ChatItem], summary: TurnSummary) {
        self.last_turn = Some(summary);
        let Some(user) = items.iter().rev()
            .find(|item| matches!(item.kind, crate::model::ItemKind::User { .. }))
            .map(|item| item.id) else { return };
        match self.turns.iter_mut().find(|(id, _)| *id == user) {
            Some(entry) => entry.1 = summary,
            None => self.turns.push((user, summary)),
        }
    }

    pub fn turn_of(&self, user: crate::model::ItemId) -> Option<&TurnSummary> {
        self.turns.iter().find(|(id, _)| *id == user).map(|(_, summary)| summary)
    }

    pub fn new(mode: PermissionMode) -> Self {
        ChatState {
            mode,
            model: None,
            effort: None,
            stats: None,
            auto_compaction: true,
            reported_auto_compaction: None,
            context_after_compaction: false,
            queue: Queue::default(),
            title: None,
            session_ref: None,
            provider_session_id: None,
            native_confirmed: false,
            commands: Vec::new(),
            running: false,
            compacting: false,
            synced: false,
            live: None,
            last_turn: None,
            turns: Vec::new(),
        }
    }

    pub fn context_tokens(&self) -> Option<u64> {
        self.stats.as_ref()?.context_usage.as_ref()?.tokens
    }

    pub fn set_context_usage(&mut self, tokens: Option<u64>, window: Option<u64>) {
        let stats = self.stats.get_or_insert_with(Stats::default);
        let context_window = window.filter(|size| *size > 0)
            .or_else(|| stats.context_usage.as_ref().map(|usage| usage.context_window)).unwrap_or_default();
        stats.context_usage = Some(ContextUsage {
            tokens, context_window,
            percent: tokens.filter(|_| context_window > 0).map(|n| (100. * n as f64 / context_window as f64).clamp(0., 100.)),
        });
        if tokens.is_some() { self.context_after_compaction = false; }
    }

    pub fn compacted(&mut self, after: Option<u64>) {
        self.set_context_usage(after, None);
        self.context_after_compaction = after.is_none();
    }

    pub fn context_percent(&self) -> Option<f64> {
        self.stats.as_ref().and_then(|stats| stats.context_usage.as_ref()).and_then(|usage| usage.percent)
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;
    use crate::model::{ChatItem, ItemKind};

    fn user(id: u64) -> ChatItem {
        ChatItem { id, revision: 0, sent_at: None, kind: ItemKind::User { text: "hi".into() } }
    }

    #[test]
    fn finished_turns_stay_under_the_user_message_that_started_them() {
        let mut state = ChatState::new(PermissionMode::Ask);
        let first = LiveTurn::new(1_000).summary(3_000);
        let second = LiveTurn::new(5_000).summary(9_000);
        state.finish_turn(&[user(1)], first);
        state.finish_turn(&[user(1), user(4)], second);
        state.finish_turn(&[user(1), user(4)], second);
        assert_eq!(state.turns, vec![(1, first), (4, second)]);
        assert_eq!(state.turn_of(1).unwrap().total, Duration::from_secs(2));
        assert_eq!(state.last_turn, Some(second));
        state.finish_turn(&[], first);
        assert_eq!(state.turns.len(), 2);
    }
}
