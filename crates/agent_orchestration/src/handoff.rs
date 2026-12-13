//! Host-directed handoff between isolated tasks. Only scalar fields of
//! explicitly named final results can travel with the user's new instructions.
use std::collections::BTreeSet;

use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::flow::project_field;
use crate::store::{load, revoked};
use crate::{
    Context, Delivery, Error, Inputs, Outcome, Owner, Result, State, Store, Transfer, valid_id,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffField {
    pub transfer: Transfer,
    pub attempt: Uuid,
    /// Optional fields may be omitted for space only. They still require
    /// authorization, a current successful attempt and a valid scalar.
    pub required: bool,
}

#[derive(Clone)]
pub struct HandoffPlan {
    pub run: Uuid,
    pub version: u32,
    pub target: String,
    pub goal: String,
    pub question: String,
    pub constraints: Vec<String>,
    /// Required fields first, then optional fields in declaration order.
    pub fields: Vec<HandoffField>,
    /// UTF-8 length of the compact JSON Inputs object, including escaping.
    pub budget_bytes: usize,
}

/// Host-only receipt. Retains the host's instructions and field references,
/// never the worker's result text, native handles, tools or grants.
pub struct Handoff {
    owner: Owner,
    plan: HandoffPlan,
    omitted: Vec<HandoffField>,
    bytes: usize,
    digest: [u8; 32],
}

impl Handoff {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Host manifest, outside the payload sent to the next worker.
    pub fn omitted(&self) -> &[HandoffField] {
        &self.omitted
    }
}

impl HandoffPlan {
    fn validate(&self, ctx: &Context) -> Result<()> {
        let mut keys = BTreeSet::from(["goal", "question", "constraints"]);
        if !valid_id(&self.target)
            || self.goal.trim().is_empty()
            || self.question.trim().is_empty()
            || self.constraints.iter().any(|s| s.trim().is_empty())
            || !(1..=32 - keys.len()).contains(&self.fields.len())
        {
            return Err(Error::Invalid("handoff plan"));
        }
        for field in &self.fields {
            let t = &field.transfer;
            if t.task != self.target || !ctx.transfers.contains(t) {
                return Err(Error::Unauthorized);
            }
            if !valid_id(&t.input) || !keys.insert(&t.input) {
                return Err(Error::Invalid("handoff input"));
            }
        }
        Ok(())
    }
}

impl Store {
    /// Supply fresh source grants, original inputs and the exact approved
    /// Transfers. Once the host has selected a comparison winner, only
    /// that attempt can contribute. This never grants permission to run.
    pub fn handoff(&self, owner: &Owner, plan: &HandoffPlan, ctx: &Context) -> Result<Handoff> {
        Ok(self.resolve_handoff(owner, plan, ctx)?.0)
    }

    /// Resolve again just before use. Do not cache the returned plaintext.
    /// Give it only to this target through a separately authorized request.
    /// The three mandatory host keys are goal, question and constraints
    /// (the last is a JSON array encoded as a string).
    pub fn handoff_inputs(
        &self,
        owner: &Owner,
        target: &str,
        handoff: &Handoff,
        ctx: &Context,
    ) -> Result<Inputs> {
        if owner != &handoff.owner || target != handoff.plan.target {
            return Err(Error::Unauthorized);
        }
        let (current, inputs) = self.resolve_handoff(owner, &handoff.plan, ctx)?;
        if current.digest != handoff.digest || current.omitted != handoff.omitted {
            return Err(Error::Stale);
        }
        Ok(inputs)
    }

    fn resolve_handoff(
        &self,
        owner: &Owner,
        plan: &HandoffPlan,
        ctx: &Context,
    ) -> Result<(Handoff, Inputs)> {
        plan.validate(ctx)?;
        let tx = self.db.unchecked_transaction()?;
        if revoked(&tx, &owner.key()?)? {
            return Err(Error::Unauthorized);
        }
        let run = load(&tx, owner, plan.run)?;
        let status = &run.status;
        if status.version != plan.version
            || status.stopped.is_some()
            || !matches!(status.outcome, Some(Outcome::Succeeded | Outcome::Partial))
        {
            return Err(Error::Stale);
        }
        let (body, chosen_version, winner): (String, Option<u32>, Option<String>) = tx
            .query_row(
                "SELECT i.body,c.version,c.attempt FROM inbox i LEFT JOIN choices c ON c.run=i.run
                 WHERE i.run=?1 ORDER BY i.version DESC LIMIT 1",
                [plan.run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(Error::Stale)?;
        if run.comparison && winner.is_none() {
            return Err(Error::State);
        }
        let report: Delivery = serde_json::from_str(&body)?;
        if report.run != plan.run
            || report.version != plan.version
            || Some(report.outcome) != status.outcome
            || chosen_version.is_some_and(|version| version != plan.version)
        {
            return Err(Error::Stale);
        }

        let mut inputs = Inputs::from([
            ("goal".into(), plan.goal.clone()),
            ("question".into(), plan.question.clone()),
            (
                "constraints".into(),
                serde_json::to_string(&plan.constraints)?,
            ),
        ]);
        let mut optional = Vec::new();
        for field in &plan.fields {
            let t = &field.transfer;
            let (index, task) = status
                .tasks
                .iter()
                .enumerate()
                .find(|(_, task)| task.id == t.source)
                .ok_or(Error::Stale)?;
            if task.blocked.is_some()
                || winner
                    .as_ref()
                    .is_some_and(|id| id != &field.attempt.to_string())
            {
                return Err(Error::Unauthorized);
            }
            let entry = report.entries.get(index).ok_or(Error::Stale)?;
            let a = task.current().ok_or(Error::Stale)?;
            if task.state != State::Succeeded
                || a.state != State::Succeeded
                || a.stop.is_some()
                || a.ticket.run() != plan.run
                || a.ticket.attempt() != field.attempt
                || entry.task != t.source
                || entry.state != State::Succeeded
                || entry.attempt != Some(field.attempt)
                || entry.output != a.output
            {
                return Err(Error::Stale);
            }
            run.recheck(ctx, index)?;
            let value = project_field(a.output.as_deref().ok_or(Error::Stale)?, &t.field)?;
            if field.required {
                inputs.insert(t.input.clone(), value);
            } else {
                optional.push((field, value));
            }
        }
        let mut payload = serde_json::to_vec(&inputs)?;
        if payload.len() > plan.budget_bytes {
            return Err(Error::Invalid("handoff budget"));
        }
        let mut omitted = Vec::new();
        for (field, value) in optional {
            let key = &field.transfer.input;
            inputs.insert(key.clone(), value);
            let candidate = serde_json::to_vec(&inputs)?;
            if candidate.len() <= plan.budget_bytes {
                payload = candidate;
            } else {
                inputs.remove(key);
                omitted.push(field.clone());
            }
        }
        tx.commit()?;
        let receipt = Handoff {
            owner: owner.clone(),
            plan: plan.clone(),
            omitted,
            bytes: payload.len(),
            digest: Sha256::digest(payload).into(),
        };
        Ok((receipt, inputs))
    }
}
