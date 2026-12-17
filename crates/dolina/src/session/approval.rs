//! Revocable grants owned by one live conversation. Neither the grants nor
//! their UI handles are reconstructed from a log, a fork or a handoff.
use super::*;
use super::command_rule::{self, Words};
use crate::crew::development::scratch::MemberTest;
use crate::extensions::approval::Prompt;

// Isolated member tests do not correspond to native tool rows. Keep their
// display-only ids out of the driver's and archived phases' id ranges.
fn test_row(prompt: u64) -> u64 {
    u64::MAX - prompt
}

pub(crate) enum MemberDecision {
    Waiting,
    Once,
    Denied,
    Cancelled,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CommandRule {
    /// Commands that start with one of these prefixes, in the same context.
    Prefixes(Vec<Words>),
    /// Exactly this command text, when no prefix can describe it.
    Exact(String),
}

/// What "allow in this conversation" would grant for a pending command.
pub(crate) struct CommandOffer {
    context: String,
    pub(crate) rule: CommandRule,
}

impl CommandOffer {
    pub(crate) fn label(&self) -> Option<String> {
        match &self.rule {
            CommandRule::Prefixes(prefixes) => Some(command_rule::label(prefixes)),
            CommandRule::Exact(_) => None,
        }
    }

    pub(crate) fn names(&self) -> Option<String> {
        match &self.rule {
            CommandRule::Prefixes(prefixes) => Some(command_rule::names(prefixes)),
            CommandRule::Exact(_) => None,
        }
    }
}

#[derive(PartialEq, Eq)]
enum Operation {
    Command { context: String, rule: CommandRule },
    Tests(Vec<MemberTest>),
}

#[derive(PartialEq, Eq)]
struct Scope {
    agent: AgentKind,
    project: PathBuf,
    mode: PermissionMode,
    operation: Operation,
}

struct Grant {
    scope: Scope,
    label: String,
}

#[derive(Default)]
pub(super) struct Grants {
    active: HashMap<u64, Grant>,
    lines: HashMap<u64, Receipt>,
    tests: HashMap<u64, Option<bool>>,
}

struct Receipt {
    origin: u64,
    summary: String,
}

impl Grants {
    pub(super) fn clear_active(&mut self) {
        self.active.clear();
    }

    pub(super) fn archive(&mut self) {
        self.clear_active();
        // The next native stage restarts its item ids from one.
        self.lines.retain(|&id, _| id >= ARCHIVE_BASE);
    }
}

impl Session {
    fn scope(&self, operation: Operation) -> Scope {
        Scope { agent: self.agent, project: self.project().into(), mode: self.mode(), operation }
    }

    fn native_command(&self, tool: &Tool) -> Option<&agent_core::CommandScope> {
        if self.agent != AgentKind::Codex
            || tool.status != ToolStatus::AwaitingApproval
            || matches!(self.mode(), PermissionMode::Plan | PermissionMode::ReadOnly)
        {
            return None;
        }
        self.runner.driver().command_approval_scope(tool.approval_request.as_deref()?)
    }

    /// The rule "allow in this conversation" would add for this request:
    /// command prefixes when the shell script can be read reliably, otherwise
    /// the exact command text.
    pub(crate) fn command_offer(&self, tool: &Tool) -> Option<CommandOffer> {
        let native = self.native_command(tool)?;
        let prefixes =
            native.argv.as_deref().and_then(command_rule::commands).and_then(|c| command_rule::offer(&c));
        Some(CommandOffer {
            context: native.context.clone(),
            rule: prefixes.map_or_else(|| CommandRule::Exact(native.command.clone()), CommandRule::Prefixes),
        })
    }

    fn same_place(&self, scope: &Scope) -> bool {
        scope.agent == self.agent && scope.project == self.project() && scope.mode == self.mode()
    }

    /// The grant that answers this request: an exact grant for the same text,
    /// or prefix grants that together cover every simple command it runs.
    fn command_grant(&self, native: &agent_core::CommandScope) -> Option<u64> {
        let mut rules: Vec<(u64, &CommandRule)> = self
            .grants
            .active
            .iter()
            .filter(|(_, grant)| self.same_place(&grant.scope))
            .filter_map(|(&id, grant)| match &grant.scope.operation {
                Operation::Command { context, rule } if *context == native.context => Some((id, rule)),
                _ => None,
            })
            .collect();
        rules.sort_by_key(|(id, _)| *id);
        if let Some((id, _)) =
            rules.iter().find(|(_, rule)| matches!(rule, CommandRule::Exact(text) if *text == native.command))
        {
            return Some(*id);
        }
        let commands = native.argv.as_deref().and_then(command_rule::commands)?;
        let mut origin = None;
        for words in &commands {
            let (id, _) = rules.iter().find(|(_, rule)| match rule {
                CommandRule::Prefixes(prefixes) => prefixes.iter().any(|prefix| command_rule::covers(prefix, words)),
                CommandRule::Exact(_) => false,
            })?;
            origin.get_or_insert(*id);
        }
        origin
    }

    fn grant_for(&self, scope: &Scope) -> Option<u64> {
        self.grants.active.iter().filter(|(_, grant)| grant.scope == *scope).map(|(&id, _)| id).min()
    }

    fn record_grant(&mut self, id: u64, scope: Scope, label: String) {
        let origin = self.grant_for(&scope).unwrap_or(id);
        self.grants.active.entry(origin).or_insert(Grant { scope, label: label.clone() });
        self.grants.lines.insert(id, Receipt { origin, summary: label });
    }

    // Check the native request again after the dock exit animation. Record
    // the grant only after the one-shot reply actually reached the pipe.
    pub(crate) fn allow_command_here(&mut self, id: u64, request: &str, cx: &mut Context<Self>) {
        let Some(Pending::Approval { item_id, tool }) = self.pending() else { return };
        if item_id != id || tool.approval_request.as_deref() != Some(request) {
            return;
        }
        let Some(offer) = self.command_offer(tool) else { return };
        let label = offer.label().unwrap_or_else(|| crate::timeline::command_of(tool));
        let scope = self.scope(Operation::Command { context: offer.context, rule: offer.rule });
        if self.send_command_accept(request) {
            self.record_grant(id, scope, label);
        }
        self.sync(cx);
    }

    fn send_command_accept(&mut self, request: &str) -> bool {
        self.runner
            .respond(
                request,
                Answer::Approval { choice: ApprovalChoice::Allow, edited: None, reason: String::new() },
            )
            .map_err(|error| log::warn!("command approval failed: {error}"))
            .is_ok()
    }

    /// Run before rendering native changes so a repeated request never flashes
    /// the dock or steals focus. Only live requests can receive an answer.
    pub(super) fn reuse_commands(&mut self) {
        if self.grants.active.is_empty()
            || !self.runner.has_process()
            || self.runner.driver().activity() != Activity::Waiting
        {
            return;
        }
        let matches: Vec<_> = self
            .runner
            .driver()
            .items()
            .iter()
            .filter_map(|item| {
                let ItemKind::Tool(tool) = &item.kind else { return None };
                let origin = self.command_grant(self.native_command(tool)?)?;
                let summary = self.grants.active[&origin].label.clone();
                Some((item.id, tool.approval_request.clone()?, origin, summary))
            })
            .collect();
        for (id, request, origin, summary) in matches {
            if self.send_command_accept(&request) {
                self.grants.lines.insert(id, Receipt { origin, summary });
            }
        }
    }

    fn test_scope(&self, prompt: &Prompt) -> Option<(Scope, String)> {
        let mut tests = prompt.member_tests.clone()?;
        if tests.is_empty() || matches!(self.mode(), PermissionMode::ReadOnly | PermissionMode::Plan) {
            return None;
        }
        // Compare the runner's actual executable and arguments, not the
        // formatted preview, member index or temporary snapshot directory.
        for test in &mut tests {
            test.member = 0;
        }
        tests.sort_by(|a, b| a.label.cmp(&b.label));
        tests.dedup();
        let names = tests.iter().map(|test| test.label.as_str()).collect::<Vec<_>>().join("、");
        Some((self.scope(Operation::Tests(tests)), format!("子智能体测试 · {names}")))
    }

    pub(super) fn present_tests(&mut self, prompt: &Prompt, cx: &mut Context<Self>) -> bool {
        if prompt.member_tests.is_none() || self.grants.tests.contains_key(&test_row(prompt.id)) {
            return false;
        }
        if let Some((scope, summary)) = self.test_scope(prompt)
            && self.grant_for(&scope).is_some()
        {
            return self.accept_tests(prompt.id, scope, summary, cx);
        }
        self.test_receipt(prompt.id, None, cx);
        false
    }

    pub(crate) fn allow_tests_here(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(prompt) = self.extension_prompt().filter(|p| p.id == id)
            && let Some((scope, summary)) = self.test_scope(prompt)
            && self.accept_tests(id, scope, summary, cx)
        {
            self.set_extension_approval(None);
            cx.notify();
            cx.emit(SessionEvent::Updated);
        }
    }

    fn accept_tests(&mut self, id: u64, scope: Scope, summary: String, cx: &mut Context<Self>) -> bool {
        let Some(gate) = self.extension_stage.as_ref().and_then(|s| s.gate.as_ref()) else { return false };
        if !gate.decide(id, true) {
            return false;
        }
        self.record_grant(test_row(id), scope, summary);
        self.test_receipt(id, Some(true), cx);
        true
    }

    pub(super) fn test_receipt(&mut self, id: u64, decision: Option<bool>, cx: &mut Context<Self>) {
        let row = test_row(id);
        self.grants.tests.insert(row, decision);
        if let Some(index) = self.index_of(row) {
            self.changed_rows.insert(index);
        } else {
            self.append_row(Item {
                id: row,
                sent_at: None,
                kind: ItemKind::Notice { level: Level::Info, text: "子智能体独立测试".into() },
                attachments: vec![],
                markdown: None,
                expanded: false,
                fresh_lines: None,
                watch: None,
                deadline: None,
                approval_since: None,
                born: Some(Instant::now()),
                toggled: None,
                images_panel: None,
            });
        }
        self.mark_turn_rows();
        self.finish_frame(cx);
    }

    pub(crate) fn member_decision(&self, row: u64) -> Option<MemberDecision> {
        Some(match self.grants.tests.get(&row)? {
            Some(true) => MemberDecision::Once,
            Some(false) => MemberDecision::Denied,
            None if self.extension_prompt().is_some_and(|p| test_row(p.id) == row) => MemberDecision::Waiting,
            None => MemberDecision::Cancelled,
        })
    }

    pub(crate) fn grant_line(&self, id: u64) -> Option<(&str, bool, bool)> {
        let line = self.grants.lines.get(&id)?;
        Some((&line.summary, self.grants.active.contains_key(&line.origin), line.origin != id))
    }

    pub(crate) fn revoke_grant(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(origin) = self.grants.lines.get(&id).map(|line| line.origin) else { return };
        if self.grants.active.remove(&origin).is_none() {
            return;
        }
        for (&row, line) in &self.grants.lines {
            if line.origin == origin
                && let Some(index) = self.index_of(row)
            {
                self.changed_rows.insert(index);
            }
        }
        self.finish_frame(cx);
        cx.emit(SessionEvent::Notify("已撤回授权，下次会重新询问。".into()));
        cx.notify();
    }
}
