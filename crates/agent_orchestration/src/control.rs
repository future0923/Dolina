//! Execution rules for a governed flow. The immutable definition, selected
//! templates and approval receipts live in the same transaction as attempts.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::flow::{matches_field, project_field};
use crate::scheduler::Run;
use crate::{Context, Error, Flow, Inputs, Request, Result, Rule, State, Task, TaskStatus};

/// Host-issued permission to forward this one field, in this flow only.
#[derive(Debug, Clone, PartialEq, Eq, Ord, PartialOrd)]
pub struct Transfer {
    pub source: String,
    pub field: String,
    pub task: String,
    pub input: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: Uuid,
    pub prompt: String,
    pub input: Option<String>,
    pub expires_ms: u64,
    pub approved: bool,
    digest: Option<[u8; 32]>,
}

/// A response is accepted only for the current one-time question. Host must
/// retain any supplied text separately until the attempt has been claimed.
pub enum Decision<'a> {
    Approve,
    Provide(&'a str),
    Reject,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Control {
    pub rules: BTreeMap<String, Rule>,
    optional: Vec<Task>,
    optional_pins: BTreeMap<String, [u8; 32]>,
    appended: BTreeMap<String, Vec<String>>,
    pub initial: Option<[u8; 32]>,
}

pub(crate) enum Next {
    Ready,
    Blocked(State),
    Ask(Question),
}
pub(crate) enum Iteration {
    Done,
    Again,
    Exhausted,
}

impl Control {
    pub fn new(flow: &Flow, pins: &[[u8; 32]], ctx: &Context) -> Result<Self> {
        flow.validate()?;
        let mut optional_pins = BTreeMap::new();
        for t in &flow.optional {
            optional_pins.insert(t.id.clone(), ctx.fingerprint(&flow.bundle, t)?);
        }
        let initial =
            Some(Sha256::digest(serde_json::to_vec(&(flow, pins, &optional_pins))?).into());
        Ok(Self {
            initial,
            rules: flow.rules.clone(),
            optional: flow.optional.clone(),
            optional_pins,
            ..Self::default()
        })
    }

    /// Explicitly authorize every extra input. Routing decisions are read by
    /// the scheduler only. They never implicitly forward the source document.
    pub fn authorize(&self, t: &Task, ctx: &Context) -> Result<()> {
        let Some(rule) = self.rules.get(&t.id) else {
            return Ok(());
        };
        let (grant, _) = ctx.routes.get(&t.agent).ok_or(Error::Unauthorized)?;
        for m in &rule.mappings {
            let route = Transfer {
                source: m.source.clone(),
                field: m.field.clone(),
                task: t.id.clone(),
                input: m.input.clone(),
            };
            if !grant.inputs.contains(&m.input) || !ctx.transfers.contains(&route) {
                return Err(Error::Unauthorized);
            }
        }
        for extra in [
            rule.gate.as_ref().and_then(|g| g.input.as_ref()),
            rule.repeat.as_ref().and_then(|r| r.feedback.as_ref()),
        ]
        .into_iter()
        .flatten()
        {
            if !grant.inputs.contains(extra) {
                return Err(Error::Unauthorized);
            }
        }
        Ok(())
    }

    pub fn iteration(&self, task: &TaskStatus, text: &str) -> Result<Iteration> {
        let Some(repeat) = self.rules.get(&task.id).and_then(|r| r.repeat.as_ref()) else {
            return Ok(Iteration::Done);
        };
        if matches_field(text, &repeat.field, &repeat.until)? {
            return Ok(Iteration::Done);
        }
        if task.attempts.len() >= repeat.max_rounds as usize {
            return Ok(Iteration::Exhausted);
        }
        if let Some(field) = &repeat.feedback {
            project_field(text, field)?;
        }
        Ok(Iteration::Again)
    }

    pub fn spent(&self, t: &TaskStatus) -> bool {
        self.rules
            .get(&t.id)
            .and_then(|r| r.repeat.as_ref())
            .is_some_and(|rep| t.attempts.len() >= rep.max_rounds as usize)
    }
}

impl Run {
    fn output(&self, id: &str) -> Result<&str> {
        self.status
            .tasks
            .iter()
            .find(|t| {
                t.id == id
                    && t.state == State::Succeeded
                    && t.blocked != Some(crate::StopReason::Revoked)
            })
            .and_then(TaskStatus::current)
            .and_then(|a| a.output.as_deref())
            .ok_or(Error::State)
    }

    fn mapped(&self, task: &TaskStatus, rule: &Rule) -> Result<Inputs> {
        let mut values = Inputs::new();
        for mapping in &rule.mappings {
            let value = project_field(self.output(&mapping.source)?, &mapping.field)?;
            values.insert(mapping.input.clone(), value);
        }
        if let Some(key) = rule.repeat.as_ref().and_then(|r| r.feedback.as_ref())
            && let Some(prior) = task
                .attempts
                .iter()
                .rev()
                .find(|a| a.state == State::Succeeded)
        {
            let text = prior.output.as_deref().ok_or(Error::State)?;
            values.insert(key.clone(), project_field(text, key)?);
        }
        Ok(values)
    }

    pub fn next(&self, index: usize) -> Result<Next> {
        let task = &self.status.tasks[index];
        let Some(rule) = self.control.rules.get(&task.id) else {
            return Ok(Next::Ready);
        };
        if let Some(cond) = &rule.when
            && !matches_field(self.output(&cond.source)?, &cond.field, &cond.equals)?
        {
            return Ok(Next::Blocked(State::Omitted));
        }
        self.mapped(task, rule)?;
        if let Some(gate) = &rule.gate
            && task.question.is_none()
        {
            let expires_ms = self.status.deadline_ms.min(
                self.last_ms
                    .saturating_add(u64::from(gate.timeout_seconds) * 1000),
            );
            return Ok(Next::Ask(Question {
                id: Uuid::new_v4(),
                prompt: gate.prompt.clone(),
                input: gate.input.clone(),
                expires_ms,
                approved: false,
                digest: None,
            }));
        }
        Ok(Next::Ready)
    }

    pub fn fill(&self, n: usize, ctx: &Context, request: &mut Request) -> Result<()> {
        let task = &self.status.tasks[n];
        let Some(rule) = self.control.rules.get(&task.id) else {
            return Ok(());
        };
        let mut fields = self.mapped(task, rule)?;
        if rule.gate.is_some() {
            let q = task
                .question
                .as_ref()
                .filter(|q| q.approved && q.expires_ms > self.last_ms)
                .ok_or(Error::Unauthorized)?;
            if let Some(input) = &q.input {
                let answer = ctx.answers.get(&q.id).ok_or(Error::Unauthorized)?;
                if q.digest != Some(Sha256::digest(answer.as_bytes()).into()) {
                    return Err(Error::Unauthorized);
                }
                fields.insert(input.clone(), answer.clone());
            }
        }
        request.inputs.extend(fields);
        Ok(())
    }

    pub fn decide(&mut self, id: Uuid, decision: Decision<'_>) -> Result<()> {
        let t = self
            .status
            .tasks
            .iter_mut()
            .find(|t| t.state == State::Awaiting && t.question.as_ref().is_some_and(|q| q.id == id))
            .ok_or(Error::Stale)?;
        let q = t.question.as_mut().ok_or(Error::Stale)?;
        match decision {
            Decision::Reject => {
                t.state = State::Declined;
                return Ok(());
            }
            Decision::Provide(text)
                if q.input.is_some() && !text.trim().is_empty() && text.len() <= 4096 =>
            {
                q.digest = Some(Sha256::digest(text.as_bytes()).into());
            }
            Decision::Approve if q.input.is_none() => {}
            _ => return Err(Error::Invalid("approval response")),
        }
        q.approved = true;
        t.state = State::Pending;
        Ok(())
    }

    pub fn append(&mut self, op: &str, ids: &[&str], ctx: &Context) -> Result<bool> {
        if op.trim().is_empty()
            || op.len() > 256
            || ids.is_empty()
            || ids.len() > self.control.optional.len()
        {
            return Err(Error::Invalid("append operation"));
        }
        let selected: Vec<Task> = self
            .control
            .optional
            .iter()
            .filter(|t| ids.contains(&t.id.as_str()))
            .cloned()
            .collect();
        if selected.len() != ids.len() {
            return Err(Error::Unauthorized);
        }
        let names: Vec<String> = selected.iter().map(|t| t.id.clone()).collect();
        if let Some(prior) = self.control.appended.get(op) {
            return if prior == &names {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if !self.status.accepting || self.status.stopped.is_some() || self.status.outcome.is_some()
        {
            return Err(Error::State);
        }
        if self.status.tasks.iter().any(|t| names.contains(&t.id)) {
            return Err(Error::Conflict);
        }
        // The enclosing transaction discards the whole batch on any failure.
        for t in selected {
            if self
                .status
                .tasks
                .iter()
                .any(|p| t.after.contains(&p.id) && p.blocked == Some(crate::StopReason::Revoked))
            {
                return Err(Error::Unauthorized);
            }
            if self.control.optional_pins.get(&t.id) != Some(&ctx.fingerprint(&self.plan, &t)?) {
                return Err(Error::Unauthorized);
            }
            self.register(&t, ctx)?;
            self.plan.workflow.tasks.push(t);
        }
        let flow = &mut self.plan.workflow;
        flow.finish.after = flow
            .tasks
            .iter()
            .filter(|t| !flow.tasks.iter().any(|child| child.after.contains(&t.id)))
            .map(|t| t.id.clone())
            .collect();
        self.plan.validate()?;
        self.control.appended.insert(op.into(), names);
        if self.control.appended.values().map(Vec::len).sum::<usize>()
            == self.control.optional.len()
        {
            self.status.accepting = false;
        }
        Ok(true)
    }
}
